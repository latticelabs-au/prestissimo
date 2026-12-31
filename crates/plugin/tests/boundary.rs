//! The boundary between Prestissimo and a plugin: every type crosses as JSON, an exported plugin
//! answers through the C functions `export!` generates, a panic stays on the plugin's side and
//! runs none of its code afterwards, and a message over 16 MiB never reaches the host.
//!
//! Run with `.\build.ps1 test --release -p prestissimo-plugin --all-features`.

use prestissimo_plugin::abi::LoadedPlugin;
use prestissimo_plugin::testkit::TestHost;
use prestissimo_plugin::*;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::PathBuf;

/// A plugin for these tests: it shows a screen headed "echo" when its mode opens, panics on the
/// action `!`, and logs "echo dropped" when it is dropped.
struct Echo {
    host: Host,
}

impl Drop for Echo {
    fn drop(&mut self) {
        self.host.log("echo dropped");
    }
}

impl Plugin for Echo {
    fn new(host: Host) -> Self {
        Echo { host }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::ModeOpened => self.host.show(Screen { header: Some("echo".into()), body: Body::Text(Vec::new()), actions: Vec::new(), back: None, tabs: Vec::new(), loading: false }),
            Event::Action { key: '!', .. } => panic!("Echo was asked to panic"),
            _ => {}
        }
    }
}

export!(Echo);

fn round_trips<T: Serialize + DeserializeOwned + PartialEq + Debug>(values: &[T]) {
    for value in values {
        let json = serde_json::to_string(value).unwrap();
        let back: T = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{json} does not parse back: {e}"));
        assert_eq!(&back, value, "{json}");
    }
}

fn row(id: &str, text: &str) -> Row {
    Row { id: id.into(), text: text.into(), detail: Some("4 h".into()), mark: Some("▶".into()), dim: true, search: Some("folded".into()), cells: Vec::new() }
}

fn list() -> List {
    List {
        id: "books".into(),
        sections: vec![Section { title: Some("Continue Listening".into()), rows: vec![row("b1", "Dusk")] }, Section { title: None, rows: vec![row("b2", "Emma")] }],
        search: Search::Local,
        cursor: Some("b2".into()),
        columns: vec![Column { title: "Title".into(), width: Width::Fill, align: Align::Left }, Column { title: "Length".into(), width: Width::Fixed(10), align: Align::Right }],
        empty: vec!["D on a book's page".into(), "downloads it".into()],
        mark_width: Some(6),
        none_found: Some("No books match".into()),
    }
}

fn shelves() -> Shelves {
    Shelves {
        id: "home".into(),
        shelves: vec![Shelf {
            id: "continue".into(),
            title: "Continue Listening".into(),
            cards: vec![Card { id: "b1".into(), title: "Dusk".into(), subtitle: "Frank Hammond".into(), detail: Some("2 h left".into()), progress: Some(0.25), mark: Some("▶".into()) }],
        }],
    }
}

fn form() -> Form {
    Form {
        id: "sign-in".into(),
        title: "Sign in".into(),
        fields: vec![
            Field { id: "server".into(), label: "Server".into(), value: "https://abs.example".into(), secret: false, hint: None },
            Field { id: "password".into(), label: "Password".into(), value: "hunter2".into(), secret: true, hint: None },
        ],
        submit: "Sign in".into(),
        message: Some("Wrong password".into()),
        busy: true,
    }
}

fn playing() -> Playing {
    Playing {
        source: "apple-music".into(),
        title: "Song".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        length: 215.5,
        position: 12.25,
        state: PlaybackState::Paused,
        at_ms: 1_765_800_000_000,
        speed: 1.5,
    }
}

fn song() -> SongRef {
    SongRef { id: Some("1440".into()), name: "Song".into(), artist: "Artist".into(), album: "Album".into(), length: 180.0, rating: None }
}

fn rated(rating: SongRating) -> SongRef {
    SongRef { rating: Some(rating), ..song() }
}

fn screens() -> Vec<Screen> {
    let actions = vec![Action { key: 'D', label: "download".into(), on_row: true }, Action { key: 'X', label: "sign out".into(), on_row: false }];
    let text = vec![Line { spans: vec![Span { text: "Hello".into(), tone: Tone::Accent }, Span { text: " there".into(), tone: Tone::Muted }] }];
    vec![
        Screen { header: Some("me@abs".into()), body: Body::List(list()), actions: actions.clone(), back: None, tabs: Vec::new(), loading: false },
        Screen {
            header: None,
            body: Body::Page(Page { title: "Dusk".into(), byline: Some("Frank Hammond".into()), info: vec!["21 h".into()], status: Some("Downloaded".into()), list: list(), ..Page::default() }),
            actions: actions.clone(),
            back: Some("library".into()),
            tabs: Vec::new(),
            loading: false,
        },
        Screen {
            header: None,
            body: Body::Shelves(shelves()),
            actions: Vec::new(),
            back: None,
            tabs: vec![Tab { key: '1', label: "Home".into(), selected: true }, Tab { key: '2', label: "Library".into(), selected: false }],
            loading: false,
        },
        Screen { header: None, body: Body::Form(form()), actions: Vec::new(), back: Some("servers".into()), tabs: Vec::new(), loading: false },
        Screen { header: None, body: Body::Text(text), actions, back: None, tabs: Vec::new(), loading: false },
    ]
}

fn play_request() -> PlayRequest {
    PlayRequest {
        tracks: vec![TrackSpec { source: "C:\\books\\dusk\\01.mp3".into(), start: 0.0, length: 3600.0 }, TrackSpec { source: "https://abs.example/02.mp3".into(), start: 3600.0, length: 1800.5 }],
        at: 120.5,
        speed: 1.25,
        volume: 80,
        chapters: vec![ChapterSpec { title: "One".into(), start: 0.0, end: 900.0 }],
        back_secs: 10.0,
        forward_secs: 30.0,
        title: "Dusk".into(),
        author: "Frank Hammond".into(),
    }
}

fn job() -> DownloadJob {
    DownloadJob {
        id: "b1".into(),
        files: vec![DownloadFile { id: "f1".into(), url: "https://abs.example/f1".into(), headers: vec![("Authorization".into(), "Bearer x".into())], size: Some(1024), name: "01.mp3".into() }],
    }
}

#[test]
fn every_type_round_trips_as_json() {
    let values = BTreeMap::from([("server".to_string(), "https://abs.example".to_string())]);
    // Play on after a player took over from another build's: a kind of its own, with no data.
    assert_eq!(serde_json::to_string(&Event::PlayOn).unwrap(), r#"{"kind":"play_on"}"#);
    round_trips(&[
        Event::Started,
        Event::PlayOn,
        Event::ModeOpened,
        Event::ModeClosed,
        Event::Row { list: "books".into(), row: "b1".into() },
        Event::Card { shelves: "home".into(), shelf: "continue".into(), card: "b1".into() },
        Event::Action { key: 'D', row: Some("b1".into()) },
        Event::Action { key: 'X', row: None },
        Event::Form { form: "sign-in".into(), values: values.clone() },
        Event::Search { list: "books".into(), query: "dun".into() },
        Event::Answer { id: "remove".into(), yes: true },
        Event::Back,
        Event::Player(PlayerEvent::Playing { at: 1.5 }),
        Event::Player(PlayerEvent::Paused { at: 2.5 }),
        Event::Player(PlayerEvent::Position { at: 3.5 }),
        Event::Player(PlayerEvent::Track { index: 4 }),
        Event::Player(PlayerEvent::Ended),
        Event::Player(PlayerEvent::Error { message: "no device".into(), fatal: true }),
        Event::Player(PlayerEvent::Stopped { at: 5.5 }),
        Event::Player(PlayerEvent::Speed { speed: 1.5 }),
        Event::Player(PlayerEvent::Volume { volume: 40 }),
        Event::Download(DownloadEvent::Progress { job: "b1".into(), done: 10, total: 20, waiting: true }),
        Event::Download(DownloadEvent::Done { job: "b1".into() }),
        Event::Download(DownloadEvent::Stopped { job: "b1".into() }),
        Event::Download(DownloadEvent::Failed { job: "b1".into(), message: "disk full".into() }),
        Event::Watch(playing()),
        Event::Transport(TransportCommand::Play),
        Event::Transport(TransportCommand::Pause),
        Event::Transport(TransportCommand::PlayPause),
        Event::Transport(TransportCommand::Next),
        Event::Transport(TransportCommand::Previous),
        Event::Transport(TransportCommand::Back),
        Event::Transport(TransportCommand::Forward),
        Event::Transport(TransportCommand::Seek(61.5)),
        Event::Transport(TransportCommand::Volume(70)),
        Event::Settings { values },
        Event::Quit,
    ]);

    round_trips(&screens());

    round_trips(&[
        ControlOp::NowPlaying,
        ControlOp::Play { songs: vec![song(), rated(SongRating::Explicit)], start: 0 },
        ControlOp::Enqueue { songs: vec![rated(SongRating::Clean)], next: true },
        ControlOp::Pause,
        ControlOp::Resume,
        ControlOp::TogglePause,
        ControlOp::Next,
        ControlOp::Previous,
        ControlOp::Seek(30.5),
        ControlOp::Volume(40),
        ControlOp::Queue { limit: 20 },
        ControlOp::SearchLibrary { query: "love".into(), limit: 20 },
        ControlOp::SearchCatalog { query: "love".into(), limit: 20 },
        ControlOp::Playlists,
        ControlOp::PlayPlaylist { name: "Road trip".into() },
    ]);

    round_trips(&[
        ControlAnswer::Ok,
        ControlAnswer::NowPlaying(Some(playing())),
        ControlAnswer::NowPlaying(None),
        ControlAnswer::Songs { current: Some(0), songs: vec![song(), rated(SongRating::Explicit), rated(SongRating::Clean)] },
        ControlAnswer::Playlists(vec!["Road trip".into()]),
        ControlAnswer::Error("the player is busy".into()),
    ]);

    let mut calls: Vec<HostCall> = screens().into_iter().map(HostCall::Show).collect();
    calls.extend([
        HostCall::Notice { text: "Signed in".into() },
        HostCall::Ask { id: "remove".into(), question: "Remove the download?".into() },
        HostCall::SettingsForm(form()),
        HostCall::Play(play_request()),
        HostCall::Player(PlayerCommand::Pause),
        HostCall::Player(PlayerCommand::Resume),
        HostCall::Player(PlayerCommand::Seek(12.5)),
        HostCall::Player(PlayerCommand::Speed(1.5)),
        HostCall::Player(PlayerCommand::Volume(90)),
        HostCall::Player(PlayerCommand::Stop),
        HostCall::Position,
        HostCall::ReportPlaying(Some(playing())),
        HostCall::ReportPlaying(None),
        HostCall::Download(job()),
        HostCall::StopDownload { job: "b1".into() },
        HostCall::RemoveDownload { job: "b1".into() },
        HostCall::Downloads,
        HostCall::LocalFile { job: "b1".into(), file: "f1".into() },
        HostCall::Watch { on: true },
        HostCall::Act(ControlOp::SearchLibrary { query: "love".into(), limit: 20 }),
        HostCall::DataDir,
        HostCall::Setting { key: "rows".into() },
        HostCall::SetSetting { key: "rows".into(), value: serde_json::json!({ "n": 3, "on": true }) },
        HostCall::Secret { key: "token".into() },
        HostCall::SetSecret { key: "token".into(), value: Some(Hidden("abc".into())) },
        HostCall::SetSecret { key: "token".into(), value: None },
        HostCall::Log { line: "hello".into() },
    ]);
    round_trips(&calls);

    round_trips(&[
        HostAnswer::Ok,
        HostAnswer::Refused("not yet".into()),
        HostAnswer::Position(Some(12.5)),
        HostAnswer::Position(None),
        HostAnswer::Downloads(vec![
            DownloadStatus { job: "b1".into(), state: DownloadState::Whole, done: 20, total: 20, waiting: false },
            DownloadStatus { job: "b2".into(), state: DownloadState::Partial, done: 5, total: 20, waiting: false },
            DownloadStatus { job: "b3".into(), state: DownloadState::Active, done: 6, total: 20, waiting: false },
            DownloadStatus { job: "b4".into(), state: DownloadState::Waiting, done: 0, total: 20, waiting: false },
        ]),
        HostAnswer::LocalFile(Some(PathBuf::from("C:\\data\\b1\\01.mp3"))),
        HostAnswer::LocalFile(None),
        HostAnswer::Control(ControlAnswer::Songs { current: None, songs: vec![song()] }),
        HostAnswer::DataDir(PathBuf::from("C:\\data")),
        HostAnswer::Setting(Some(serde_json::json!([1, 2]))),
        HostAnswer::Setting(None),
        HostAnswer::Secret(Some(Hidden("abc".into()))),
        HostAnswer::Secret(None),
    ]);

    // The states and tones that the values above did not use.
    round_trips(&[PlaybackState::Playing, PlaybackState::Paused, PlaybackState::Stopped]);
    round_trips(&[Tone::Normal, Tone::Muted, Tone::Dim, Tone::Accent, Tone::Warn, Tone::Bold]);
    round_trips(&[Search::Off, Search::Local, Search::Remote]);
    round_trips(&[SongRating::Explicit, SongRating::Clean]);
}

/// A song's rating is optional within API version 1: a song with none is the bytes it was before
/// the field existed, a rating is a tagged word like every other enum, and a song from a host or
/// plugin that does not know the field reads as having none.
#[test]
fn a_song_carries_its_rating_only_when_it_has_one() {
    let plain = r#"{"id":"1440","name":"Song","artist":"Artist","album":"Album","length":180.0}"#;
    assert_eq!(serde_json::to_string(&song()).unwrap(), plain, "no rating: the bytes are what they were");
    assert_eq!(serde_json::from_str::<SongRef>(plain).unwrap(), song(), "an older song has no rating");

    for (rating, word) in [(SongRating::Explicit, "explicit"), (SongRating::Clean, "clean")] {
        let line = serde_json::to_string(&rated(rating)).unwrap();
        assert_eq!(line, format!(r#"{{"id":"1440","name":"Song","artist":"Artist","album":"Album","length":180.0,"rating":{{"kind":"{word}"}}}}"#));
        assert_eq!(serde_json::from_str::<SongRef>(&line).unwrap(), rated(rating));
    }

    // A song with a field a newer API adds, and a null rating, still reads.
    let newer: SongRef = serde_json::from_str(r#"{"name":"Song","rating":null,"lyrics":"never"}"#).unwrap();
    assert_eq!(newer, SongRef { name: "Song".into(), ..SongRef::default() });
}

#[test]
fn a_newer_field_is_ignored_and_a_missing_optional_field_defaults() {
    let newer: Row = serde_json::from_str(r#"{"id":"b1","text":"Dusk","detail":"4 h","mark":"▶","dim":true,"search":"dusk","badge":"x"}"#).unwrap();
    assert_eq!(newer, Row { id: "b1".into(), text: "Dusk".into(), detail: Some("4 h".into()), mark: Some("▶".into()), dim: true, search: Some("dusk".into()), cells: Vec::new() });

    let older: Row = serde_json::from_str(r#"{"id":"b1","text":"Dusk"}"#).unwrap();
    assert_eq!(older, Row { id: "b1".into(), text: "Dusk".into(), detail: None, mark: None, dim: false, search: None, cells: Vec::new() });

    // A screen from before it could go back.
    let screen: Screen = serde_json::from_str(r#"{"body":{"kind":"text","value":[]}}"#).unwrap();
    assert_eq!(screen, Screen { header: None, body: Body::Text(Vec::new()), actions: Vec::new(), back: None, tabs: Vec::new(), loading: false });

    // A screen, a list and a row from before tabs, shelves and tables.
    let old: Screen = serde_json::from_str(r#"{"body":{"kind":"list","value":{"id":"l","sections":[{"rows":[{"id":"a","text":"A"}]}]}}}"#).unwrap();
    assert!(old.tabs.is_empty());
    let Body::List(list) = old.body else { unreachable!() };
    assert!(list.columns.is_empty() && list.sections[0].rows[0].cells.is_empty());

    // What plays, from before it had a speed: it plays at 1x.
    let playing: Playing = serde_json::from_str(r#"{"source":"apple-music","title":"Song","state":{"kind":"playing"}}"#).unwrap();
    assert_eq!((playing.speed, playing.pace()), (1.0, 1.0));
}

fn logs(test_host: &TestHost) -> Vec<String> {
    test_host
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            HostCall::Log { line } => Some(line),
            _ => None,
        })
        .collect()
}

#[test]
fn an_exported_plugin_answers_events_through_the_c_boundary() {
    let test_host = TestHost::new();
    // SAFETY: the test host's table is leaked, so it lives as long as the process.
    let vtable = unsafe { prestissimo_plugin_start(test_host.vtable()) };
    assert_eq!(vtable.api, API_VERSION);
    assert_eq!(prestissimo_plugin_api(), API_VERSION);
    assert!(!vtable.instance.is_null());

    let event = serde_json::to_vec(&Event::ModeOpened).unwrap();
    // SAFETY: the instance is live, and this is its only event at the time.
    assert_eq!(unsafe { (vtable.event)(vtable.instance, event.as_ptr(), event.len()) }, 0);

    let shows: Vec<Screen> = test_host
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            HostCall::Show(screen) => Some(screen),
            _ => None,
        })
        .collect();
    assert_eq!(shows.len(), 1, "{:?}", test_host.calls());
    assert_eq!(shows[0].header, Some("echo".into()));
    // SAFETY: the last use of the instance.
    unsafe { (vtable.drop)(vtable.instance) };
    assert_eq!(logs(&test_host), ["echo dropped"], "a plugin that did not panic is dropped");
}

#[test]
fn a_panic_in_event_is_caught_and_reported() {
    let test_host = TestHost::new();
    // SAFETY: the start function is this test binary's own, and the vtable lives for the process.
    let mut plugin = unsafe { LoadedPlugin::start(prestissimo_plugin_start, test_host.vtable()) }.unwrap();
    assert_eq!(plugin.event(&Event::ModeOpened), Ok(()));
    assert_eq!(plugin.event(&Event::Action { key: '!', row: None }), Err(Panicked));
    // A plugin that panicked runs no more of its code: every later event reports the panic, and
    // dropping it runs none of its drop.
    assert_eq!(plugin.event(&Event::ModeOpened), Err(Panicked));
    drop(plugin);
    // Still here: the panic stayed on the plugin's side of the boundary. The plugin and this host
    // share one program, so the panic went to the program's own hook and not to the host's log.
    assert!(logs(&test_host).is_empty(), "{:?}", logs(&test_host));
}

#[test]
fn a_plugin_that_panicked_is_not_dropped_even_through_the_raw_table() {
    let test_host = TestHost::new();
    // SAFETY: the test host's table is leaked, so it lives as long as the process.
    let vtable = unsafe { prestissimo_plugin_start(test_host.vtable()) };
    let event = serde_json::to_vec(&Event::Action { key: '!', row: None }).unwrap();
    // SAFETY: the instance is live, and this is its only event at the time.
    assert_eq!(unsafe { (vtable.event)(vtable.instance, event.as_ptr(), event.len()) }, abi::EVENT_PANICKED);
    // A host that calls drop anyway still runs none of the plugin's code.
    // SAFETY: the last use of the instance.
    unsafe { (vtable.drop)(vtable.instance) };
    assert!(logs(&test_host).is_empty(), "the plugin's drop ran after its panic: {:?}", logs(&test_host));
}

#[test]
fn data_dir_is_an_error_when_refused_never_an_empty_path() {
    let test_host = TestHost::new();
    let host = test_host.host();
    let dir = host.data_dir().expect("the test host answers a folder");
    assert!(dir.is_absolute(), "{}", dir.display());

    test_host.answer_with(|call| match call {
        HostCall::DataDir => HostAnswer::Refused("The plugin has stopped.".into()),
        _ => HostAnswer::Ok,
    });
    assert_eq!(host.data_dir(), Err("The plugin has stopped.".to_string()));

    // A relative path would put the plugin's files in whatever folder Prestissimo started in.
    test_host.answer_with(|_| HostAnswer::DataDir(PathBuf::new()));
    assert!(host.data_dir().is_err());
    test_host.answer_with(|_| HostAnswer::DataDir(PathBuf::from("relative")));
    assert!(host.data_dir().is_err());
}

#[test]
fn a_message_over_16_mib_is_refused() {
    let test_host = TestHost::new();
    let host = test_host.host();
    let huge = "x".repeat(MAX_MESSAGE + 1);
    host.show(Screen { header: None, body: Body::Text(vec![Line { spans: vec![Span { text: huge, tone: Tone::Normal }] }]), actions: Vec::new(), back: None, tabs: Vec::new(), loading: false });

    let calls = test_host.calls();
    assert!(!calls.iter().any(|c| matches!(c, HostCall::Show(_))), "the screen reached the host");
    let logs: Vec<&str> = calls
        .iter()
        .filter_map(|c| match c {
            HostCall::Log { line } => Some(line.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(logs.len(), 1, "{logs:?}");
    assert!(logs[0].contains("refused") && logs[0].contains("16 MiB"), "{}", logs[0]);
}

/// A track's address may carry a token: its Debug form shows the scheme and host, or a path's
/// file name, and never the rest.
#[test]
fn a_tracks_debug_form_never_shows_a_token() {
    let url = TrackSpec { source: "https://me:pw@abs.example.com/s/ses-1/track/2?token=s3cret".into(), start: 1.0, length: 2.0 };
    let shown = format!("{url:?}");
    assert!(shown.contains("https://abs.example.com/...") && shown.contains("start: 1.0"), "{shown}");
    assert!(!shown.contains("s3cret") && !shown.contains("ses-1") && !shown.contains("pw"), "{shown}");
    let path = TrackSpec { source: r"C:\Users\me\Books\Part 1.mp3".into(), start: 0.0, length: 0.0 };
    let shown = format!("{path:?}");
    assert!(shown.contains("Part 1.mp3") && !shown.contains("Users"), "{shown}");
    let shown = format!("{:?}", HostCall::Play(PlayRequest { tracks: vec![url], ..PlayRequest::default() }));
    assert!(!shown.contains("s3cret"), "{shown}");
}

/// A download's headers and address may carry a token: its Debug form names the headers only,
/// and shows the address's scheme and host.
#[test]
fn a_downloads_debug_form_never_shows_a_token() {
    let file = DownloadFile {
        id: "f1".into(),
        url: "https://abs.example.com/api/items/li-1/file/2?token=s3cret".into(),
        headers: vec![("Authorization".into(), "Bearer t0ken".into())],
        size: Some(10),
        name: "Part 1.mp3".into(),
    };
    let shown = format!("{:?}", HostCall::Download(DownloadJob { id: "j1".into(), files: vec![file] }));
    assert!(shown.contains("Authorization") && shown.contains("https://abs.example.com/...") && shown.contains("Part 1.mp3"), "{shown}");
    assert!(!shown.contains("t0ken") && !shown.contains("s3cret") && !shown.contains("li-1"), "{shown}");
}

/// A submitted form or settings page may hold a password, and a form may come filled in with one:
/// their Debug forms name the fields and show a secret field's value as dots, never the text.
#[test]
fn a_forms_debug_form_never_shows_a_secret() {
    let values: BTreeMap<String, String> = [("server".to_string(), "abs.example".to_string()), ("password".to_string(), "q0,hunter".to_string())].into();
    for event in [Event::Settings { values: values.clone() }, Event::Form { form: "sign-in".into(), values }] {
        let shown = format!("{event:?}");
        assert!(shown.contains("\"server\"") && shown.contains("\"password\""), "the fields are named: {shown}");
        assert!(!shown.contains("q0,hunter") && !shown.contains("abs.example"), "{shown}");
    }
    let shown = format!("{:?}", HostCall::SettingsForm(form()));
    assert!(!shown.contains("hunter2"), "{shown}");
    assert!(shown.contains("https://abs.example") && shown.contains("Wrong password"), "what is not secret still shows: {shown}");
    let shown = format!("{:?}", Event::Action { key: 'p', row: Some("b1".into()) });
    assert_eq!(shown, r#"Action { key: 'p', row: Some("b1") }"#);
}
