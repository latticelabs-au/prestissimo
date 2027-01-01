//! What survives between runs (volume, the last view, whether Autoplay is on and whether the
//! sidebar shows, and the choices made in Settings) in `%APPDATA%\prestissimo\state.json`, and
//! where prestissimo keeps its files.
//!
//! The plugins turned off in Settings are in the same file, under `plugins_off`, read and written
//! on their own ([`load_plugins_off`], [`save_plugins_off`]), and so is the audio output chosen,
//! under `output` ([`load_output`], [`save_output`]). Every write keeps the fields it does not
//! write, so none loses another's.

use crate::app::View;
use anyhow::{Context, Result};
use prestissimo_apple::ContentRating;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Saved {
    /// 0.0..=1.0
    pub volume: f64,
    pub view: View,
    /// Autoplay: when the queue runs out, music like its last song follows (on unless turned off).
    pub autoplay: bool,
    /// The sidebar shows on a wide enough terminal (on unless turned off with `b`).
    pub sidebar: bool,
    /// The lyrics pane is open when the player starts (Settings; off unless turned on).
    pub lyrics: bool,
    /// Which songs are left out of search results, pages, Autoplay and stations: none, the
    /// explicit ones, or the clean versions (Settings' "Hide songs"; none by default).
    pub hide: Hide,
    /// The engine warms Windows' protected playback path as the player starts (Settings; on
    /// unless turned off).
    pub warm_up: bool,
    /// Closing the window leaves the player playing, and its icon opens the window again
    /// (Settings; on unless turned off). Off, closing the window quits the player.
    pub keep_playing: bool,
    /// How often the library syncs again while the player runs (Settings; off by default).
    pub auto_sync: AutoSync,
    /// The screen the player starts on (Settings; Home by default, as the web app starts).
    pub open_on: OpenOn,
}

impl Default for Saved {
    fn default() -> Self {
        Saved {
            volume: 0.5,
            view: View::Search,
            autoplay: true,
            sidebar: true,
            lyrics: false,
            hide: Hide::Off,
            warm_up: true,
            keep_playing: true,
            auto_sync: AutoSync::Off,
            open_on: OpenOn::Home,
        }
    }
}

impl Saved {
    /// The view the player starts on: the one Settings' "Open on" names, or the last one.
    pub fn start_view(&self) -> View {
        match self.open_on {
            OpenOn::Home => View::Home,
            OpenOn::Search => View::Search,
            OpenOn::Songs => View::Songs,
            OpenOn::Last => self.view,
        }
    }
}

/// Which songs Settings' "Hide songs" leaves out, wherever they are listed from Apple Music, and
/// from the library's search results. One choice of three, so the two filters can never both be on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hide {
    /// Everything shows.
    #[default]
    Off,
    /// Songs Apple rates explicit stay out.
    Explicit,
    /// Songs Apple rates clean (an edited version of an explicit one) stay out, so the original
    /// shows; songs with no rating, which never had an edit, stay.
    Clean,
}

impl Hide {
    /// In the order Left and Right cycle through them.
    pub const ALL: [Hide; 3] = [Hide::Off, Hide::Explicit, Hide::Clean];

    /// The persisted name.
    pub fn name(self) -> &'static str {
        match self {
            Hide::Off => "off",
            Hide::Explicit => "explicit",
            Hide::Clean => "clean",
        }
    }

    pub fn from_name(name: &str) -> Option<Hide> {
        Hide::ALL.into_iter().find(|h| h.name() == name)
    }

    /// What Settings shows.
    pub fn label(self) -> &'static str {
        match self {
            Hide::Off => "Off",
            Hide::Explicit => "Explicit songs",
            Hide::Clean => "Clean versions",
        }
    }

    /// Whether anything is left out.
    pub fn is_on(self) -> bool {
        self != Hide::Off
    }

    /// Whether a song or album rated `rating` is left out: only the rating this choice names,
    /// which is one comparison.
    #[inline]
    pub fn hides(self, rating: ContentRating) -> bool {
        matches!((self, rating), (Hide::Explicit, ContentRating::Explicit) | (Hide::Clean, ContentRating::Clean))
    }
}

/// How often the library syncs again while the player runs (Settings' "Auto sync every").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoSync {
    #[default]
    Off,
    Hour,
    SixHours,
    Day,
}

impl AutoSync {
    /// In the order Left and Right cycle through them.
    pub const ALL: [AutoSync; 4] = [AutoSync::Off, AutoSync::Hour, AutoSync::SixHours, AutoSync::Day];

    /// The persisted name.
    pub fn name(self) -> &'static str {
        match self {
            AutoSync::Off => "off",
            AutoSync::Hour => "1h",
            AutoSync::SixHours => "6h",
            AutoSync::Day => "24h",
        }
    }

    pub fn from_name(name: &str) -> Option<AutoSync> {
        AutoSync::ALL.into_iter().find(|a| a.name() == name)
    }

    /// What Settings shows.
    pub fn label(self) -> &'static str {
        match self {
            AutoSync::Off => "Off",
            AutoSync::Hour => "1 hour",
            AutoSync::SixHours => "6 hours",
            AutoSync::Day => "24 hours",
        }
    }

    /// The time between syncs; None when off.
    pub fn every(self) -> Option<Duration> {
        let hours = match self {
            AutoSync::Off => return None,
            AutoSync::Hour => 1,
            AutoSync::SixHours => 6,
            AutoSync::Day => 24,
        };
        Some(Duration::from_secs(hours * 3600))
    }
}

/// The screen the player starts on (Settings' "Open on").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenOn {
    #[default]
    Home,
    Search,
    Songs,
    /// Wherever the player was when it last closed.
    Last,
}

impl OpenOn {
    /// In the order Left and Right cycle through them.
    pub const ALL: [OpenOn; 4] = [OpenOn::Home, OpenOn::Search, OpenOn::Songs, OpenOn::Last];

    /// The persisted name.
    pub fn name(self) -> &'static str {
        match self {
            OpenOn::Home => "home",
            OpenOn::Search => "search",
            OpenOn::Songs => "songs",
            OpenOn::Last => "last",
        }
    }

    pub fn from_name(name: &str) -> Option<OpenOn> {
        OpenOn::ALL.into_iter().find(|o| o.name() == name)
    }

    /// What Settings shows.
    pub fn label(self) -> &'static str {
        match self {
            OpenOn::Home => "Home",
            OpenOn::Search => "Search",
            OpenOn::Songs => "Songs",
            OpenOn::Last => "Last screen",
        }
    }
}

fn dir_from(var: &str) -> PathBuf {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("prestissimo")
}

/// `%APPDATA%\prestissimo`: roaming settings.
pub fn config_dir() -> PathBuf {
    dir_from("APPDATA")
}

/// `%LOCALAPPDATA%\prestissimo`: logs and caches.
pub fn local_dir() -> PathBuf {
    dir_from("LOCALAPPDATA")
}

/// Appends a line about the headless player to `%LOCALAPPDATA%\prestissimo\headless.log`, with the
/// time and the process, best effort. For a failure nobody may be looking at (the player has no
/// window and no console).
pub fn log_headless(what: &str) {
    let log = local_dir().join("headless.log");
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    crate::engine::log_line(&log, &format!("{now} prestissimo --headless (pid {}): {what}", std::process::id()));
}

pub fn state_path() -> PathBuf {
    config_dir().join("state.json")
}

/// Where Apple Music's queue is kept between runs: `%LOCALAPPDATA%\prestissimo\queue.json`, on
/// this PC only (it can be megabytes, so it does not roam with the settings). See
/// [`crate::queue_file`].
pub fn queue_path() -> PathBuf {
    local_dir().join("queue.json")
}

/// The saved state, or defaults when the file is missing or unreadable. A field the file does not
/// have (one written before it existed), or has in a form not understood, keeps its default.
pub fn load(path: &Path) -> Saved {
    read_json(path).map_or_else(Saved::default, |json| saved_of(&json))
}

/// The saved state and the audio output chosen, as [`load`] and [`load_output`] read them, from one
/// read of the file: what the player reads before it serves its pipe (Settings' warm-up and the
/// output, for its engine link), so its start parses the file once there.
pub fn load_with_output(path: &Path) -> (Saved, Option<crate::output::Choice>) {
    match read_json(path) {
        Some(json) => (saved_of(&json), output_of(&json)),
        None => (Saved::default(), None),
    }
}

/// The file as JSON; None when it is missing or unreadable.
fn read_json(path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<serde_json::Value>(&text).ok()
}

/// The saved state in the file's JSON (see [`load`]).
fn saved_of(json: &serde_json::Value) -> Saved {
    let mut saved = Saved::default();
    if let Some(v) = json.get("volume").and_then(|v| v.as_f64()).filter(|v| v.is_finite()) {
        saved.volume = v.clamp(0.0, 1.0);
    }
    if let Some(view) = json.get("view").and_then(|v| v.as_str()).and_then(View::from_name) {
        saved.view = view;
    }
    let flag = |key: &str| json.get(key).and_then(|v| v.as_bool());
    if let Some(on) = flag("autoplay") {
        saved.autoplay = on;
    }
    if let Some(on) = flag("sidebar") {
        saved.sidebar = on;
    }
    if let Some(on) = flag("lyrics") {
        saved.lyrics = on;
    }
    // Before "Hide songs" had three choices the file held a flag, "hide_explicit": it reads as
    // hide explicit. The choice, once saved, wins over a flag left behind.
    if let Some(on) = flag("hide_explicit") {
        saved.hide = if on { Hide::Explicit } else { Hide::Off };
    }
    if let Some(hide) = json.get("hide").and_then(|v| v.as_str()).and_then(Hide::from_name) {
        saved.hide = hide;
    }
    if let Some(on) = flag("warm_up") {
        saved.warm_up = on;
    }
    if let Some(on) = flag("keep_playing") {
        saved.keep_playing = on;
    }
    if let Some(every) = json.get("auto_sync").and_then(|v| v.as_str()).and_then(AutoSync::from_name) {
        saved.auto_sync = every;
    }
    if let Some(open_on) = json.get("open_on").and_then(|v| v.as_str()).and_then(OpenOn::from_name) {
        saved.open_on = open_on;
    }
    saved
}

/// Writes atomically (temp file, then rename) so a crash never leaves a torn file. The fields it
/// does not write (the plugins turned off, say) stay as they are.
pub fn save(path: &Path, saved: &Saved) -> Result<()> {
    let json = serde_json::json!({
        "volume": saved.volume,
        "view": saved.view.name(),
        "autoplay": saved.autoplay,
        "sidebar": saved.sidebar,
        "lyrics": saved.lyrics,
        "hide": saved.hide.name(),
        "warm_up": saved.warm_up,
        "keep_playing": saved.keep_playing,
        "auto_sync": saved.auto_sync.name(),
        "open_on": saved.open_on.name(),
    });
    write_fields(path, json)
}

/// The plugins turned off in Settings, by id (their folders' names): every other plugin in the
/// plugins folder loads. None when the file is missing or unreadable.
pub fn load_plugins_off(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    json.get("plugins_off").and_then(|v| v.as_array()).map(|ids| ids.iter().filter_map(|id| id.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

/// The audio output chosen in Settings, or None for the system default (and when the file is
/// missing or unreadable).
pub fn load_output(path: &Path) -> Option<crate::output::Choice> {
    output_of(&read_json(path)?)
}

/// The audio output chosen in the file's JSON (see [`load_output`]).
fn output_of(json: &serde_json::Value) -> Option<crate::output::Choice> {
    let o = json.get("output")?;
    let id = o.get("id")?.as_str().filter(|id| !id.is_empty())?.to_owned();
    let name = o.get("name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).unwrap_or("The chosen output").to_owned();
    Some(crate::output::Choice { id, name })
}

/// Writes the output chosen (None: the system default), keeping the rest of the file.
pub fn save_output(path: &Path, choice: Option<&crate::output::Choice>) -> Result<()> {
    let value = choice.map_or(serde_json::Value::Null, |c| serde_json::json!({ "id": c.id, "name": c.name }));
    write_fields(path, serde_json::json!({ "output": value }))
}

/// Writes the plugins turned off, keeping the rest of the file.
pub fn save_plugins_off(path: &Path, off: &[String]) -> Result<()> {
    write_fields(path, serde_json::json!({ "plugins_off": off }))
}

/// Writes `fields` (a JSON object) into the file atomically, over what it holds: its other
/// fields stay. A file that cannot be read as an object starts afresh.
fn write_fields(path: &Path, fields: serde_json::Value) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut json = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    if let (Some(all), serde_json::Value::Object(new)) = (json.as_object_mut(), fields) {
        all.extend(new);
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&json)?).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn round_trips_and_clamps_and_survives_garbage() {
        let dir = std::env::temp_dir().join(format!("prestissimo-state-test-{}", std::process::id()));
        let path = dir.join("state.json");
        assert_eq!(load(&path), Saved::default(), "missing file gives defaults");
        let s = Saved { volume: 0.35, view: View::Albums, ..Saved::default() };
        let t = Instant::now();
        save(&path, &s).unwrap();
        assert_eq!(load(&path), s);
        assert!(t.elapsed() < Duration::from_millis(250), "save + load took {:?}", t.elapsed());
        std::fs::write(&path, r#"{"volume": 7.5, "view": "nonsense"}"#).unwrap();
        assert_eq!(load(&path), Saved { volume: 1.0, view: View::Search, ..Saved::default() });
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load(&path), Saved::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autoplay_round_trips_and_an_older_file_without_it_keeps_it_on() {
        let dir = std::env::temp_dir().join(format!("prestissimo-state-autoplay-test-{}", std::process::id()));
        let path = dir.join("state.json");
        let off = Saved { volume: 0.2, view: View::Queue, autoplay: false, ..Saved::default() };
        save(&path, &off).unwrap();
        assert_eq!(load(&path), off, "off survives a restart");
        let on = Saved { autoplay: true, ..off };
        save(&path, &on).unwrap();
        assert_eq!(load(&path), on);
        // A state file from before Autoplay existed: everything else reads as before, Autoplay is on.
        std::fs::write(&path, r#"{"volume": 0.8, "view": "albums"}"#).unwrap();
        assert_eq!(load(&path), Saved { volume: 0.8, view: View::Albums, ..Saved::default() });
        // Not a boolean: the default.
        std::fs::write(&path, r#"{"volume": 0.8, "view": "albums", "autoplay": "no"}"#).unwrap();
        assert!(load(&path).autoplay);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_sidebar_choice_round_trips_and_an_older_file_without_it_shows_it() {
        let dir = std::env::temp_dir().join(format!("prestissimo-state-sidebar-test-{}", std::process::id()));
        let path = dir.join("state.json");
        let off = Saved { volume: 0.4, view: View::Home, sidebar: false, ..Saved::default() };
        save(&path, &off).unwrap();
        assert_eq!(load(&path), off, "off survives a restart, and so does Home");
        let on = Saved { sidebar: true, ..off };
        save(&path, &on).unwrap();
        assert_eq!(load(&path), on);
        // A state file from before the sidebar existed: everything else reads as before, it shows.
        std::fs::write(&path, r#"{"volume": 0.8, "view": "songs", "autoplay": false}"#).unwrap();
        assert_eq!(load(&path), Saved { volume: 0.8, view: View::Songs, autoplay: false, ..Saved::default() });
        // Not a boolean: the default.
        std::fs::write(&path, r#"{"sidebar": 0}"#).unwrap();
        assert!(load(&path).sidebar);
        // Every view's name reads back as that view.
        for v in View::EVERY {
            assert_eq!(View::from_name(v.name()), Some(v));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_settings_choice_round_trips() {
        let dir = std::env::temp_dir().join(format!("prestissimo-state-settings-test-{}", std::process::id()));
        let path = dir.join("state.json");
        let base = Saved { volume: 0.3, view: View::Queue, ..Saved::default() };
        let mut cases = vec![
            Saved { lyrics: true, ..base },
            Saved { hide: Hide::Explicit, ..base },
            Saved { hide: Hide::Clean, ..base },
            Saved { warm_up: false, ..base },
            Saved { keep_playing: false, ..base },
            Saved { lyrics: true, hide: Hide::Clean, warm_up: false, keep_playing: false, autoplay: false, sidebar: false, ..base },
        ];
        cases.extend(AutoSync::ALL.map(|auto_sync| Saved { auto_sync, ..base }));
        cases.extend(OpenOn::ALL.map(|open_on| Saved { open_on, ..base }));
        for s in cases {
            save(&path, &s).unwrap();
            assert_eq!(load(&path), s, "{s:?} survives a restart");
        }
        // Every name reads back as itself, and nothing else reads as one.
        for a in AutoSync::ALL {
            assert_eq!(AutoSync::from_name(a.name()), Some(a));
        }
        for o in OpenOn::ALL {
            assert_eq!(OpenOn::from_name(o.name()), Some(o));
        }
        for h in Hide::ALL {
            assert_eq!(Hide::from_name(h.name()), Some(h));
        }
        assert_eq!(Hide::from_name("both"), None);
        assert_eq!(AutoSync::from_name("2h"), None);
        assert_eq!(OpenOn::from_name("queue"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hide_songs_saves_as_a_choice_and_an_old_hide_explicit_flag_reads_as_explicit() {
        let dir = std::env::temp_dir().join(format!("prestissimo-state-hide-test-{}", std::process::id()));
        let path = dir.join("state.json");
        std::fs::create_dir_all(&dir).unwrap();
        // Written under its own name, as the choice's name.
        for hide in Hide::ALL {
            save(&path, &Saved { hide, ..Saved::default() }).unwrap();
            let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(json.get("hide").and_then(|v| v.as_str()), Some(hide.name()));
            assert_eq!(load(&path).hide, hide);
        }
        // What v0.3.1 and before wrote: a flag. On is hide explicit, off is show all.
        std::fs::write(&path, r#"{"volume": 0.5, "hide_explicit": true}"#).unwrap();
        assert_eq!(load(&path).hide, Hide::Explicit);
        std::fs::write(&path, r#"{"volume": 0.5, "hide_explicit": false}"#).unwrap();
        assert_eq!(load(&path).hide, Hide::Off);
        // Saving over such a file writes the choice, and the choice wins over the flag left in it.
        std::fs::write(&path, r#"{"volume": 0.5, "hide_explicit": true}"#).unwrap();
        save(&path, &Saved { hide: Hide::Clean, ..Saved::default() }).unwrap();
        assert_eq!(load(&path).hide, Hide::Clean);
        save(&path, &Saved { hide: Hide::Off, ..Saved::default() }).unwrap();
        assert_eq!(load(&path).hide, Hide::Off, "turned off, the flag left behind does not turn it back on");
        // A name nobody wrote, or a value of another kind: the flag, else the default.
        std::fs::write(&path, r#"{"hide": "both", "hide_explicit": true}"#).unwrap();
        assert_eq!(load(&path).hide, Hide::Explicit);
        std::fs::write(&path, r#"{"hide": 2}"#).unwrap();
        assert_eq!(load(&path).hide, Hide::Off);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_choice_hides_only_the_rating_it_names() {
        for rating in [ContentRating::None, ContentRating::Explicit, ContentRating::Clean] {
            assert!(!Hide::Off.hides(rating), "show all hides nothing");
        }
        assert_eq!([ContentRating::None, ContentRating::Explicit, ContentRating::Clean].map(|r| Hide::Explicit.hides(r)), [false, true, false]);
        assert_eq!([ContentRating::None, ContentRating::Explicit, ContentRating::Clean].map(|r| Hide::Clean.hides(r)), [false, false, true]);
        assert_eq!(Hide::ALL.map(Hide::is_on), [false, true, true]);
    }

    #[test]
    fn an_older_file_without_the_settings_fields_loads_with_their_defaults() {
        let dir = std::env::temp_dir().join(format!("prestissimo-state-old-test-{}", std::process::id()));
        let path = dir.join("state.json");
        std::fs::create_dir_all(&dir).unwrap();
        // Exactly what v0.2.0 wrote.
        std::fs::write(&path, "{\n  \"autoplay\": false,\n  \"sidebar\": false,\n  \"view\": \"playlists\",\n  \"volume\": 0.65\n}").unwrap();
        let s = load(&path);
        assert_eq!(s, Saved { volume: 0.65, view: View::Playlists, autoplay: false, sidebar: false, ..Saved::default() });
        assert!(!s.lyrics && s.hide == Hide::Off && s.warm_up);
        assert_eq!((s.auto_sync, s.open_on), (AutoSync::Off, OpenOn::Home));
        assert_eq!(s.start_view(), View::Home, "it starts on Home, as before");
        // Values of the wrong kind or unknown names keep the defaults too.
        std::fs::write(&path, r#"{"lyrics": "yes", "hide_explicit": 1, "warm_up": null, "keep_playing": "no", "auto_sync": "weekly", "open_on": 3}"#).unwrap();
        assert_eq!(load(&path), Saved::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keep_playing_is_on_unless_saved_off() {
        let dir = std::env::temp_dir().join(format!("prestissimo-state-keep-playing-test-{}", std::process::id()));
        let path = dir.join("state.json");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(Saved::default().keep_playing, "it is on by default");
        // A file written before the setting existed, and a missing file: on.
        std::fs::write(&path, r#"{"volume": 0.5, "view": "songs"}"#).unwrap();
        assert!(load(&path).keep_playing);
        let _ = std::fs::remove_file(&path);
        assert!(load(&path).keep_playing);
        // Saved off: off. Saved on: on.
        std::fs::write(&path, r#"{"keep_playing": false}"#).unwrap();
        assert!(!load(&path).keep_playing);
        std::fs::write(&path, r#"{"keep_playing": true}"#).unwrap();
        assert!(load(&path).keep_playing);
        // Not a boolean: the default, which is on.
        std::fs::write(&path, r#"{"keep_playing": "no"}"#).unwrap();
        assert!(load(&path).keep_playing);
        // It is written under its own name, and reads back.
        save(&path, &Saved { keep_playing: false, ..Saved::default() }).unwrap();
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(json.get("keep_playing"), Some(&serde_json::Value::Bool(false)));
        assert!(!load(&path).keep_playing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_plugins_turned_off_round_trip_and_survive_the_rest_of_the_state() {
        let dir = std::env::temp_dir().join(format!("prestissimo-state-plugins-test-{}", std::process::id()));
        let path = dir.join("state.json");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(load_plugins_off(&path).is_empty(), "a missing file turns nothing off");
        let s = Saved { volume: 0.3, view: View::Queue, ..Saved::default() };
        save(&path, &s).unwrap();
        save_plugins_off(&path, &["audiobooks".into(), "scrobbler".into()]).unwrap();
        assert_eq!(load(&path), s, "the rest of the state stays");
        assert_eq!(load_plugins_off(&path), ["audiobooks", "scrobbler"]);
        save(&path, &Saved { volume: 0.9, ..s }).unwrap();
        assert_eq!(load_plugins_off(&path), ["audiobooks", "scrobbler"], "saving the state keeps the list");
        save_plugins_off(&path, &[]).unwrap();
        assert!(load_plugins_off(&path).is_empty());
        assert_eq!(load(&path), Saved { volume: 0.9, ..s });
        // Garbage and the wrong kinds turn nothing off, and a write over garbage starts afresh.
        std::fs::write(&path, r#"{"plugins_off": "audiobooks"}"#).unwrap();
        assert!(load_plugins_off(&path).is_empty());
        std::fs::write(&path, "not json").unwrap();
        assert!(load_plugins_off(&path).is_empty());
        save_plugins_off(&path, &["x".into()]).unwrap();
        assert_eq!((load_plugins_off(&path), load(&path)), (vec!["x".to_string()], Saved::default()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_output_chosen_round_trips_and_survives_the_rest_of_the_state() {
        use crate::output::Choice;
        let dir = std::env::temp_dir().join(format!("prestissimo-state-output-test-{}", std::process::id()));
        let path = dir.join("state.json");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load_output(&path), None, "a missing file is the system default");
        let s = Saved { volume: 0.3, ..Saved::default() };
        save(&path, &s).unwrap();
        save_plugins_off(&path, &["x".into()]).unwrap();
        let choice = Choice { id: "{0.0.0.00000000}.{abc}".into(), name: "Headphones (USB)".into() };
        save_output(&path, Some(&choice)).unwrap();
        assert_eq!(load_output(&path), Some(choice.clone()));
        assert_eq!((load(&path), load_plugins_off(&path)), (s, vec!["x".to_string()]), "the rest stays");
        assert_eq!(load_with_output(&path), (s, Some(choice.clone())), "both from one read");
        save(&path, &Saved { volume: 0.9, ..s }).unwrap();
        assert_eq!(load_output(&path), Some(choice), "saving the state keeps the choice");
        save_output(&path, None).unwrap();
        assert_eq!(load_output(&path), None, "back to the system default");
        // Garbage and the wrong kinds are the system default.
        for text in [r#"{"output": "x"}"#, r#"{"output": {"id": 3}}"#, r#"{"output": {"id": ""}}"#, "not json"] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(load_output(&path), None, "{text}");
            assert_eq!(load_with_output(&path), (Saved::default(), None), "{text}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_on_picks_the_start_view() {
        let s = Saved { view: View::Queue, ..Saved::default() };
        assert_eq!(Saved { open_on: OpenOn::Home, ..s }.start_view(), View::Home);
        assert_eq!(Saved { open_on: OpenOn::Search, ..s }.start_view(), View::Search);
        assert_eq!(Saved { open_on: OpenOn::Songs, ..s }.start_view(), View::Songs);
        assert_eq!(Saved { open_on: OpenOn::Last, ..s }.start_view(), View::Queue);
        assert_eq!(AutoSync::Off.every(), None);
        assert_eq!(AutoSync::SixHours.every(), Some(Duration::from_secs(6 * 3600)));
    }
}
