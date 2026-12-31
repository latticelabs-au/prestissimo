use super::*;
use crate::app::View;
use crate::inbox::inbox;
use crate::{FakeCatalog, RecordingEngine, Saved};
use crate::inproc::SongInfo;
use prestissimo_protocol::{Command as Engine, Event as EngineEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the stand-in plugin saw and what it reports.
#[derive(Default)]
struct Seen {
    opened: usize,
    closed: usize,
    audio: bool,
    playing: bool,
    speed: f64,
    chapters: bool,
    /// Its body is shelves: the arrows move along one.
    shelf: bool,
    question: Option<String>,
    keys: Vec<KeyCode>,
    handles: Vec<KeyCode>,
    commands: Vec<Command>,
    refuse: Option<String>,
    mailbox: Option<Mailbox>,
}

/// A plugin that plays nothing: it starts playing when its thread says so ("take"), as a book
/// player would after its first Play, and pauses when its thread says "paused".
struct Fake(Arc<Mutex<Seen>>, &'static str, &'static str);

impl Plugin for Fake {
    fn title(&self) -> &str {
        self.1
    }
    fn id(&self) -> &str {
        self.2
    }
    fn attach(&mut self, mailbox: Mailbox) {
        self.0.lock().unwrap().mailbox = Some(mailbox);
    }
    fn open(&mut self) {
        self.0.lock().unwrap().opened += 1;
    }
    fn close(&mut self) {
        self.0.lock().unwrap().closed += 1;
    }
    fn holds_audio(&self) -> bool {
        self.0.lock().unwrap().audio
    }
    fn key(&mut self, key: KeyEvent) -> Reply {
        let mut s = self.0.lock().unwrap();
        s.keys.push(key.code);
        if s.handles.contains(&key.code) {
            Reply::Handled
        } else {
            Reply::Ignored
        }
    }
    fn message(&mut self, message: Box<dyn Any + Send>) {
        let mut s = self.0.lock().unwrap();
        match message.downcast::<&str>().map(|m| *m) {
            Ok("take") => {
                s.audio = true;
                s.playing = true;
            }
            Ok("paused") => s.playing = false,
            Ok("drop") => {
                s.audio = false;
                s.playing = false;
            }
            _ => {}
        }
    }
    fn draw(&self, buf: &mut Buffer, area: Rect, _now: Instant) {
        buf.set_string(area.x, area.y, "Fake screen", ratatui::style::Style::new());
    }
    fn now_playing(&self, _now: Instant) -> Option<NowPlaying> {
        let s = self.0.lock().unwrap();
        s.audio.then(|| NowPlaying {
            song: SongInfo { name: "Chapter 11".into(), album: "The Book".into(), artist: "A. Writer".into(), ..SongInfo::default() },
            state: if s.playing { "playing" } else { "paused" }.into(),
            position: 125.0,
            duration: 2245.0,
            volume_percent: 100,
        })
    }
    fn command(&mut self, command: Command) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        s.commands.push(command);
        match command {
            Command::PlayPause => s.playing = !s.playing,
            Command::Pause => s.playing = false,
            Command::Play => s.playing = true,
            _ => {}
        }
        if let Command::Speed(v) = command {
            s.speed = v;
        }
        s.refuse.clone().map_or(Ok(()), Err)
    }
    fn speed(&self) -> f64 {
        let s = self.0.lock().unwrap().speed;
        if s == 0.0 { 1.0 } else { s }
    }
    fn has_speed(&self) -> bool {
        self.0.lock().unwrap().chapters
    }
    fn question(&self) -> Option<&str> {
        // Leaked for the test: the stand-in's question is a few bytes, asked once.
        self.0.lock().unwrap().question.clone().map(|q| &*Box::leak(q.into_boxed_str()))
    }
    fn hints(&self) -> Vec<crate::app::source::Hint> {
        use crate::app::source::Hint;
        vec![Hint::new("enter open", 0, 10), Hint::new("0 Apple Music", 4, 11)]
    }
    fn has_chapters(&self) -> bool {
        self.0.lock().unwrap().chapters
    }
    fn arrows_move(&self) -> bool {
        self.0.lock().unwrap().shelf
    }
    fn wants_tick(&self) -> bool {
        let s = self.0.lock().unwrap();
        s.audio && s.playing
    }
}

type Player = App<FakeCatalog, RecordingEngine>;

fn player_with(songs: usize, plugins: usize) -> (Player, Arc<Mutex<Seen>>) {
    let saved = Saved { view: View::Songs, ..Saved::default() };
    let mut app = App::new(FakeCatalog::demo(songs), RecordingEngine::default(), saved);
    app.set_rows(10);
    app.engine_mut().take_sent();
    let (notifier, events) = inbox();
    app.set_inbox(events);
    let seen = Arc::new(Mutex::new(Seen::default()));
    if plugins > 0 {
        app.add_plugin(Box::new(Fake(seen.clone(), "Fake", "fake")), &notifier);
    }
    if plugins > 1 {
        app.add_plugin(Box::new(Fake(Arc::new(Mutex::new(Seen::default())), "Other", "other")), &notifier);
    }
    (app, seen)
}

fn player() -> (Player, Arc<Mutex<Seen>>) {
    player_with(4, 1)
}

fn key(app: &mut Player, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    app.prepare();
}

fn alt(app: &mut Player, c: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));
    app.prepare();
}

/// What the plugin's thread says (it started playing: "take"; it paused: "paused"; it let go:
/// "drop").
fn says(app: &mut Player, seen: &Arc<Mutex<Seen>>, what: &'static str) {
    let mailbox = seen.lock().unwrap().mailbox.clone().unwrap();
    mailbox.send(what);
    app.poll_inbox();
}

/// An Apple Music song playing at 42 s.
fn music(app: &mut Player) -> String {
    key(app, KeyCode::Enter);
    let id = app.current_id().unwrap().to_owned();
    app.on_engine_event(EngineEvent::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: None });
    app.engine_mut().take_sent();
    id
}

fn screen(app: &Player, w: u16, h: u16) -> String {
    let area = Rect::new(0, 0, w, h);
    let mut buf = Buffer::empty(area);
    crate::ui::draw(&mut buf, area, app);
    buf.content.iter().map(|c| c.symbol()).collect()
}

/// The top row, trimmed.
fn top(app: &Player, w: u16) -> String {
    screen(app, w, 20).chars().take(w as usize).collect::<String>().trim_end().to_owned()
}

#[test]
fn zero_moves_between_modes_and_alt_zero_leaves_a_search_as_it_was() {
    let (mut app, seen) = player();
    for c in "/2001".chars() {
        key(&mut app, KeyCode::Char(c));
    }
    assert_eq!(app.search_query(), "2001", "a plain 0 in the search box is text");
    assert_eq!(seen.lock().unwrap().opened, 0);
    alt(&mut app, '0');
    assert_eq!(seen.lock().unwrap().opened, 1);
    assert!(app.open_plugin_screen().is_some());
    key(&mut app, KeyCode::Esc);
    assert!(app.open_plugin_screen().is_some(), "Esc is the plugin's, not a way out of its mode");
    key(&mut app, KeyCode::Char('0'));
    assert_eq!(seen.lock().unwrap().closed, 1);
    assert!(app.open_plugin_screen().is_none());
    assert!(app.search_focused());
    assert_eq!(app.search_query(), "2001", "Apple Music's mode is as it was left");
    alt(&mut app, '0');
    alt(&mut app, '0');
    assert!(app.open_plugin_screen().is_none(), "Alt+0 also moves on in a plugin's mode");
}

#[test]
fn zero_goes_round_every_plugin_and_back_to_apple_music() {
    let (mut app, _) = player_with(4, 2);
    let titles = |app: &Player| app.open_plugin_screen().map(|p| p.title().to_owned());
    key(&mut app, KeyCode::Char('0'));
    assert_eq!(titles(&app).as_deref(), Some("Fake"));
    assert!(top(&app, 200).ends_with("Apple Music · Fake · 0 Other"), "{}", top(&app, 200));
    key(&mut app, KeyCode::Char('0'));
    assert_eq!(titles(&app).as_deref(), Some("Other"));
    assert!(top(&app, 200).ends_with("0 Apple Music · Fake · Other"), "{}", top(&app, 200));
    key(&mut app, KeyCode::Char('0'));
    assert_eq!(titles(&app), None);
    assert!(app.open_plugin_by_id("other"));
    assert_eq!(titles(&app).as_deref(), Some("Other"));
}

#[test]
fn without_plugins_zero_does_nothing_and_there_is_no_mode_label() {
    let (mut app, _) = player_with(4, 0);
    let view = app.view();
    key(&mut app, KeyCode::Char('0'));
    assert_eq!(app.view(), view);
    assert!(app.open_plugin_screen().is_none());
    assert!(top(&app, 200).ends_with("9 Queue"), "{}", top(&app, 200));
    let (app, _) = player();
    let row = top(&app, 200);
    assert!(row.starts_with(" prestissimo ") && row.ends_with("Apple Music · 0 Fake"), "{row}");
    assert!(!row.contains("0 Fake ▶"));
}

#[test]
fn the_mode_label_gives_way_on_a_narrow_terminal() {
    let (mut app, _) = player();
    assert!(top(&app, 200).starts_with(" prestissimo ") && top(&app, 200).ends_with("Apple Music · 0 Fake"));
    // The tabs close up before anything goes: still the whole label, no brand.
    let row = top(&app, 100);
    assert!(row.ends_with("Apple Music · 0 Fake") && !row.contains("prestissimo") && row.contains("9 Queue"), "{row}");
    // Then the tabs go short (the selected one keeps its name), and the label still shows.
    let row = top(&app, 70);
    assert!(row.ends_with("Apple Music · 0 Fake") && row.contains("1 2 3 4 5 Songs 6 7 8 9"), "{row}");
    // Then the label drops the mode on screen.
    let row = top(&app, 40);
    assert!(row.ends_with("0 Fake") && !row.contains("Apple Music") && row.contains("5 Songs"), "{row}");
    key(&mut app, KeyCode::Char('0'));
    assert!(top(&app, 40).ends_with("0 Apple Music"), "{}", top(&app, 40));
    assert!(top(&app, 24).ends_with("0 Apple Music"), "in a plugin's mode the way back always shows: {}", top(&app, 24));
    assert!(!top(&app, 24).contains("prestissimo"), "the brand gives way first");
}

/// At every width the top row has one shape in every mode: the brand in both or neither, the way
/// to the next mode and the ▶ after the source heard, the label ending in one column, and the
/// tabs never over it.
#[test]
fn the_top_row_has_one_shape_in_every_mode_at_every_width() {
    for plugins in [1, 2] {
        let (mut app, seen) = player_with(4, plugins);
        key(&mut app, KeyCode::Char('0'));
        says(&mut app, &seen, "take");
        for _ in 0..plugins {
            key(&mut app, KeyCode::Char('0'));
        }
        for w in (60..=200).step_by(5) {
            let apple = top(&app, w);
            // The first plugin's mode, then round to Apple Music's.
            key(&mut app, KeyCode::Char('0'));
            let plugin = top(&app, w);
            for _ in 0..plugins {
                key(&mut app, KeyCode::Char('0'));
            }
            assert_eq!(apple.contains("prestissimo"), plugin.contains("prestissimo"), "{w}: the brand\n{apple}\n{plugin}");
            assert!(apple.contains("0 Fake") && apple.contains("Fake ▶"), "{w}: {apple}");
            let next_in_plugin = if plugins == 1 { "0 Apple Music" } else { "0 Other" };
            assert!(plugin.contains(next_in_plugin), "{w}: {plugin}");
            assert_eq!(apple.chars().count(), plugin.chars().count(), "{w}: the label ends in one column\n{apple}\n{plugin}");
            // The tabs are whole and the label is not cut into them.
            assert!(apple.contains(" 9") && apple.contains("5 Songs") && apple.contains("0 Fake ▶"), "{w}: {apple}");
        }
    }
}

#[test]
fn in_a_plugins_mode_the_players_own_keys_are_q_0_settings_and_the_keys_list() {
    let (mut app, seen) = player();
    seen.lock().unwrap().handles = vec![KeyCode::Down];
    let view = app.view();
    key(&mut app, KeyCode::Char('0'));
    key(&mut app, KeyCode::Down);
    assert_eq!(seen.lock().unwrap().keys, [KeyCode::Down]);
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    // Nothing of Apple Music's: no view, no search, no sidebar.
    for code in [KeyCode::Char('3'), KeyCode::Char('/'), KeyCode::Esc, KeyCode::Backspace, KeyCode::Tab] {
        key(&mut app, code);
        assert!(app.open_plugin_screen().is_some(), "{code:?} leaves the plugin's mode");
    }
    alt(&mut app, '3');
    assert!(app.open_plugin_screen().is_some());
    assert_eq!(app.view(), view);
    assert!(!app.search_focused() && !app.settings_open() && !app.keys_open());
    assert!(app.engine_mut().take_sent().is_empty());
    // Settings and the keys list open from here, over the plugin's screen, and Esc goes back to it.
    key(&mut app, KeyCode::Char(','));
    assert!(app.settings_open() && app.open_plugin_screen().is_some());
    let s = screen(&app, 120, 20);
    assert!(s.contains("Settings") && s.contains("Playback") && !s.contains("Fake screen"), "{s}");
    key(&mut app, KeyCode::Esc);
    assert!(!app.settings_open() && app.open_plugin_screen().is_some());
    assert!(screen(&app, 120, 20).contains("Fake screen"));
    key(&mut app, KeyCode::Char('?'));
    assert!(app.keys_open());
    assert!(screen(&app, 120, 30).contains("Anywhere"), "the keys list is drawn");
    key(&mut app, KeyCode::Esc);
    assert!(!app.keys_open() && app.open_plugin_screen().is_some());
    // Alt+, and Alt+? too, which the plugin would otherwise take as text.
    alt(&mut app, ',');
    assert!(app.settings_open());
    alt(&mut app, ',');
    assert!(!app.settings_open());
    // `0` goes on to the next mode from Settings too, and the plugin never sees a key Settings
    // had.
    let before = seen.lock().unwrap().keys.len();
    key(&mut app, KeyCode::Char(','));
    key(&mut app, KeyCode::Char('0'));
    assert!(!app.settings_open() && app.open_plugin_screen().is_none(), "0 leaves Settings and the mode");
    assert_eq!(seen.lock().unwrap().keys.len(), before + 1, "only the `,` that opened Settings, which the plugin left");
    key(&mut app, KeyCode::Char('0'));
    // q quits, from a mode and from Settings.
    key(&mut app, KeyCode::Char(','));
    key(&mut app, KeyCode::Char('q'));
    assert!(app.should_quit());
}

#[test]
fn switching_modes_never_changes_what_is_heard() {
    let (mut app, seen) = player();
    let id = music(&mut app);
    key(&mut app, KeyCode::Char('0'));
    assert!(app.engine_mut().take_sent().is_empty(), "Apple Music plays on in the plugin's mode");
    assert_eq!(app.player().state, PlayState::Playing);
    assert_eq!(app.now_playing().unwrap().song.catalog_id.as_deref(), Some(id.as_str()));
    assert!(top(&app, 120).ends_with("0 Apple Music ▶ · Fake"), "{}", top(&app, 120));
    key(&mut app, KeyCode::Char('0'));
    assert!(app.engine_mut().take_sent().is_empty());
    assert_eq!(app.player().state, PlayState::Playing);

    // The book, started in its mode, plays on in Apple Music's.
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    app.engine_mut().take_sent();
    key(&mut app, KeyCode::Char('0'));
    assert!(seen.lock().unwrap().commands.is_empty(), "nothing was sent to the book");
    assert!(seen.lock().unwrap().playing);
    assert!(top(&app, 200).ends_with("Apple Music · 0 Fake ▶"), "{}", top(&app, 200));
}

#[test]
fn a_book_starting_pauses_apple_music_and_late_reports_about_the_song_are_stale() {
    let (mut app, seen) = player();
    let id = music(&mut app);
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    assert_eq!(app.engine_mut().take_sent(), [Engine::Pause], "the song pauses where it was");
    assert_eq!(app.player().state, PlayState::Paused);
    app.on_engine_event(EngineEvent::Ended { catalog_id: id.clone() });
    assert_eq!(app.player().state, PlayState::Paused, "nothing of Apple Music moves on under the book");
    assert!(app.engine_mut().take_sent().is_empty());
    let now = app.now_playing().unwrap();
    assert!(now.song.catalog_id.is_none(), "what is heard: the book");
    assert_eq!(now.song.name, "Chapter 11");
    assert!(app.wants_tick(), "the plugin's screen moves");
    assert!(top(&app, 120).ends_with("0 Apple Music · Fake ▶"), "{}", top(&app, 120));
}

/// A song heard while a plugin's mode is on screen: the bar shows the song, so its tick redraws.
#[test]
fn a_song_heard_in_a_plugins_mode_redraws_on_the_tick() {
    let (mut app, _seen) = player();
    music(&mut app);
    key(&mut app, KeyCode::Char('0'));
    assert!(app.open_plugin_screen().is_some(), "the plugin's mode is on screen");
    assert!(app.wants_tick(), "the song plays");
    app.take_dirty();
    app.on_tick(Instant::now() + Duration::from_secs(1));
    assert!(app.take_dirty(), "the song's bar moves in the plugin's mode");
}

#[test]
fn apple_musics_mode_shows_the_book_heard_and_playing_a_song_pauses_the_book() {
    let (mut app, seen) = player();
    music(&mut app);
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    key(&mut app, KeyCode::Char('0'));
    app.engine_mut().take_sent();
    let bar = footer(&app, 120);
    assert!(bar[1].contains("Chapter 11") && bar[1].contains("The Book"), "the book is heard: {}", bar[1]);
    // Space is the book's, not Apple Music's.
    key(&mut app, KeyCode::Char(' '));
    assert!(app.engine_mut().take_sent().is_empty(), "nothing for Apple Music");
    assert_eq!(seen.lock().unwrap().commands, [Command::PlayPause]);
    key(&mut app, KeyCode::Char(' '));
    assert!(seen.lock().unwrap().playing, "the book plays again");
    // Enter on a song plays it: the book pauses first (paused, not let go) and the bar shows the song.
    key(&mut app, KeyCode::Enter);
    let sent = app.engine_mut().take_sent();
    assert!(sent.iter().any(|c| matches!(c, Engine::Resume | Engine::Play { .. })), "{sent:?}");
    let id = app.current_id().unwrap().to_owned();
    app.on_engine_event(EngineEvent::Playing { catalog_id: id, position: 1.0, duration: 200.0, first_audio_ms: None });
    assert_eq!(seen.lock().unwrap().commands, [Command::PlayPause, Command::PlayPause, Command::Pause], "the book paused first");
    let s = seen.lock().unwrap();
    assert!(s.audio && !s.playing, "paused, not let go: its mode plays it on");
    drop(s);
    assert!(!footer(&app, 120)[1].contains("Chapter 11"), "{}", footer(&app, 120)[1]);
    assert!(top(&app, 200).ends_with("Apple Music ▶ · 0 Fake"), "{}", top(&app, 200));
    // What is heard is Apple Music again: the media keys follow.
    app.handle_media_key(MediaKey::PlayPause);
    assert_eq!(app.engine_mut().take_sent(), [Engine::Pause]);
    assert_eq!(seen.lock().unwrap().commands.len(), 3);
}

#[test]
fn media_keys_and_ai_clients_reach_what_is_heard_in_any_mode() {
    let (mut app, seen) = player();
    music(&mut app);
    let queue = app.handle_control(ControlRequest::Queue { limit: 10 });
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    key(&mut app, KeyCode::Char('0'));
    app.engine_mut().take_sent();
    app.handle_media_key(MediaKey::PlayPause);
    assert_eq!(seen.lock().unwrap().commands, [Command::PlayPause], "the book, from Apple Music's mode");
    says(&mut app, &seen, "paused");
    app.handle_media_key(MediaKey::Play);
    assert_eq!(seen.lock().unwrap().commands.last(), Some(&Command::Play), "a paused book still has the transport");
    assert_eq!(app.handle_control(ControlRequest::Pause), ControlResponse::Ok);
    assert_eq!(app.handle_control(ControlRequest::Seek { seconds: 90.0 }), ControlResponse::Ok);
    assert_eq!(seen.lock().unwrap().commands[2..], [Command::Pause, Command::Seek(90.0)]);
    assert_eq!(app.handle_control(ControlRequest::Queue { limit: 10 }), queue, "the queue is still Apple Music's");
    match app.handle_control(ControlRequest::NowPlaying) {
        ControlResponse::NowPlaying { now: Some(now), .. } => assert_eq!(now.song.name, "Chapter 11"),
        other => panic!("{other:?}"),
    }
    seen.lock().unwrap().refuse = Some("Not that.".into());
    assert_eq!(app.handle_control(ControlRequest::Next), ControlResponse::Error { message: "Not that.".into() });
    seen.lock().unwrap().refuse = None;
    assert!(app.engine_mut().take_sent().is_empty(), "none of it reached Apple Music");

    // Playing a song from an AI client, the book playing in its own mode: the book pauses.
    key(&mut app, KeyCode::Char('0'));
    app.handle_control(ControlRequest::Resume);
    assert!(seen.lock().unwrap().playing);
    let songs = vec![prestissimo_protocol::control::SongInfo { catalog_id: Some("c9".into()), name: "x".into(), ..Default::default() }];
    app.handle_control(ControlRequest::Play { songs, start: 0 });
    assert_eq!(seen.lock().unwrap().commands.last(), Some(&Command::Pause));
    assert!(!seen.lock().unwrap().playing);
    assert!(app.engine_mut().take_sent().iter().any(|c| matches!(c, Engine::Play { .. })));
    assert!(app.open_plugin_screen().is_some(), "the mode on screen stays");
    app.handle_media_key(MediaKey::PlayPause);
    assert_eq!(seen.lock().unwrap().commands.last(), Some(&Command::Pause), "the media keys are Apple Music's now");
}

#[test]
fn a_station_answer_cannot_start_playing_over_a_book() {
    use prestissimo_apple::{browse::Station, Song};
    let (mut app, seen) = player();
    app.set_browse_source(|_| {});
    app.start_station(Station { id: "radio".into(), ..Station::default() });
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    app.station_songs("radio".into(), vec![Song { catalog_id: Some("later".into()), ..Song::default() }]);
    assert!(app.queue().is_empty());
    assert!(app.engine_mut().take_sent().is_empty());
}

/// The person coming back warms nothing for Apple Music's paused song while a plugin plays: what is
/// heard is the plugin's (issue #101).
#[test]
fn coming_back_warms_nothing_for_a_paused_song_while_a_plugin_plays() {
    let (mut app, seen) = player();
    music(&mut app);
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    assert_eq!(app.player().state, PlayState::Paused);
    // The engine idles out under the paused song while the book plays on.
    app.on_engine_event(EngineEvent::Exiting { reason: "idle for 600 s".into() });
    key(&mut app, KeyCode::Char('0'));
    app.enable_auto_warm();
    app.engine_mut().take_sent();
    app.last_warm = None;
    app.person_back();
    assert!(app.engine_mut().take_sent().is_empty(), "a book plays");
    // The book paused: the song waits paused again, and coming back warms for it.
    says(&mut app, &seen, "paused");
    app.engine_mut().take_sent();
    app.last_warm = None;
    app.person_back();
    assert!(app.engine_mut().take_sent().iter().any(|cmd| matches!(cmd, Engine::Warm { .. })), "nothing plays now");
}

#[test]
fn a_plugins_mode_defers_apple_pages_and_warm_up_until_apple_musics_mode_is_back() {
    let (mut app, _) = player();
    app.go_to(View::Home);
    key(&mut app, KeyCode::Char('0'));
    let (pages, fetched) = std::sync::mpsc::channel();
    app.set_browse_source(move |page| pages.send(page).unwrap());
    app.enable_auto_warm();
    app.enable_highlight_prefetch();
    app.prepare();
    assert!(fetched.try_recv().is_err());
    assert!(app.engine_mut().take_sent().is_empty());
    key(&mut app, KeyCode::Char('0'));
    assert!(fetched.try_recv().is_ok());
    assert!(app.engine_mut().take_sent().iter().any(|cmd| matches!(cmd, Engine::Warm { .. })));
}

#[test]
fn a_plugins_mode_is_its_own_screen_under_the_players_top_row() {
    let (mut app, seen) = player();
    key(&mut app, KeyCode::Char('0'));
    let s = screen(&app, 120, 20);
    let rows: Vec<String> = s.chars().collect::<Vec<_>>().chunks(120).map(|r| r.iter().collect()).collect();
    assert!(rows[0].starts_with(" prestissimo ") && rows[0].trim_end().ends_with("0 Apple Music · Fake"), "{}", rows[0]);
    assert!(rows[1].starts_with("Fake screen"), "{}", rows[1]);
    assert!(!s.contains("1 Home"), "nothing of Apple Music: {s}");
    // The play bar and the status line are the player's, for the plugin's own source.
    assert!(rows[16].starts_with("─") && rows[17].contains("Nothing playing") && rows[19].contains("q quit"), "{:?}", &rows[16..]);
    // A book its thread starts (or stops) with Apple Music's mode on screen counts all the same.
    key(&mut app, KeyCode::Char('0'));
    music(&mut app);
    says(&mut app, &seen, "take");
    assert_eq!(app.engine_mut().take_sent(), [Engine::Pause]);
    assert!(app.now_playing().unwrap().song.catalog_id.is_none());
    says(&mut app, &seen, "drop");
    assert!(app.now_playing().unwrap().song.catalog_id.is_some(), "a plugin that let go leaves the transport to Apple Music");
    key(&mut app, KeyCode::Char(' '));
    assert!(app.engine_mut().take_sent().iter().any(|c| matches!(c, Engine::Resume | Engine::Play { .. })), "Space plays the song on");
}

/// With a 50,000-song library: keys in a plugin's mode, and Apple Music's mode drawn while a
/// book is heard, stay within a frame.
#[test]
fn a_plugin_over_a_large_library_stays_within_a_frame() {
    let (mut app, seen) = player_with(50_000, 1);
    app.set_rows(50);
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    let area = Rect::new(0, 0, 200, 60);
    let mut buf = Buffer::empty(area);
    let _budget = crate::budget_lock();
    let mut worst = Duration::ZERO;
    for n in 0..1000 {
        let t = Instant::now();
        key(&mut app, if n % 2 == 0 { KeyCode::Down } else { KeyCode::Up });
        buf.reset();
        crate::ui::draw(&mut buf, area, &app);
        worst = worst.max(t.elapsed());
    }
    key(&mut app, KeyCode::Char('0'));
    for n in 0..1000 {
        let t = Instant::now();
        key(&mut app, if n % 2 == 0 { KeyCode::Char('j') } else { KeyCode::Char('k') });
        buf.reset();
        crate::ui::draw(&mut buf, area, &app);
        worst = worst.max(t.elapsed());
    }
    eprintln!("worst key plus frame with a plugin over 50,000 songs: {worst:?}");
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

#[test]
fn altgr_keys_reach_the_plugin_as_characters() {
    let (mut app, seen) = player();
    key(&mut app, KeyCode::Char('0'));
    let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
    app.handle_key(KeyEvent::new(KeyCode::Char('@'), altgr));
    assert_eq!(seen.lock().unwrap().keys.last(), Some(&KeyCode::Char('@')), "the plugin sees AltGr characters");
    app.handle_key(KeyEvent::new(KeyCode::Char('/'), altgr));
    assert!(app.open_plugin_screen().is_some(), "AltGr / is the plugin's too");
    assert!(!app.search_focused());
}

#[test]
fn a_start_in_a_plugins_mode_holds_the_library_sync_back_until_apple_musics_mode() {
    let (mut app, _) = player();
    let synced = Arc::new(Mutex::new(0));
    let schedules = Arc::new(Mutex::new(0));
    app.defer_library_sync(true);
    let (s, t) = (synced.clone(), schedules.clone());
    app.set_settings_sync(
        move || {
            *s.lock().unwrap() += 1;
            true
        },
        move |_| *t.lock().unwrap() += 1,
        false,
    );
    app.open_plugin_by_id("fake");
    assert_eq!((*synced.lock().unwrap(), *schedules.lock().unwrap()), (0, 0), "nothing of Apple Music while the plugin's mode is up");
    key(&mut app, KeyCode::Char('0'));
    assert_eq!(*synced.lock().unwrap(), 1, "the sync due at launch runs when Apple Music's mode comes");
    assert!(*schedules.lock().unwrap() >= 1, "and the auto sync timer is told");
    key(&mut app, KeyCode::Char('0'));
    key(&mut app, KeyCode::Char('0'));
    assert_eq!(*synced.lock().unwrap(), 1, "only once");
}

/// A plugin asking for the queue with no real limit gets at most what AI clients get
/// (`QUEUE_MAX`), so a 50,000-song queue never holds the player's loop past a frame.
#[test]
fn a_plugin_asking_for_the_whole_of_a_huge_queue_gets_the_cap_within_a_frame() {
    let (mut app, _seen) = player_with(10, 1);
    let songs = (0..50_000)
        .map(|i| prestissimo_protocol::control::SongInfo { catalog_id: Some(format!("c{i}")), name: format!("Song {i}"), duration_ms: 200_000, ..Default::default() })
        .collect();
    assert_eq!(app.handle_control(ControlRequest::Play { songs, start: 0 }), ControlResponse::Ok);
    assert_eq!(app.queue().len(), 50_000);
    let _budget = crate::budget_lock();
    let mut worst = Duration::ZERO;
    for _ in 0..20 {
        let (reply, answer) = std::sync::mpsc::channel();
        let t = Instant::now();
        app.dll_plugin_update(Update::PluginAct { plugin: 0, op: ControlOp::Queue { limit: usize::MAX }, reply });
        worst = worst.max(t.elapsed());
        match answer.try_recv() {
            Ok(ControlAnswer::Songs { current: Some(0), songs }) => assert_eq!(songs.len(), prestissimo_protocol::control::QUEUE_MAX),
            other => panic!("{other:?}"),
        }
    }
    eprintln!("worst plugin queue request over a 50,000-song queue: {worst:?}");
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

/// A song a plugin queues carries the rating the plugin gave it: the queue marks an explicit song
/// with an E (a clean edit and a song with no rating have none), and the queue a plugin reads
/// gives the ratings back.
#[test]
fn a_song_a_plugin_queues_keeps_its_rating_and_the_queue_marks_the_explicit_ones() {
    let (mut app, _seen) = player();
    let song = |i: usize, rating| SongRef { id: Some(format!("q{i}")), name: format!("Queued Tune {i}"), artist: "Someone".into(), album: "Something".into(), length: 180.0, rating };
    let act = |app: &mut Player, op: ControlOp| {
        let (reply, answer) = std::sync::mpsc::channel();
        app.dll_plugin_update(Update::PluginAct { plugin: 0, op, reply });
        answer.try_recv().expect("the plugin was not answered")
    };

    // Three songs played, then one explicit song queued at the end.
    let three = vec![song(0, Some(SongRating::Explicit)), song(1, None), song(2, Some(SongRating::Clean))];
    assert_eq!(act(&mut app, ControlOp::Play { songs: three, start: 0 }), ControlAnswer::Ok);
    assert_eq!(act(&mut app, ControlOp::Enqueue { songs: vec![song(3, Some(SongRating::Explicit))], next: false }), ControlAnswer::Ok);
    let ratings: Vec<_> = app.queue().entries().iter().take(4).map(|e| e.song.rating).collect();
    let (explicit, clean, none) = (prestissimo_apple::ContentRating::Explicit, prestissimo_apple::ContentRating::Clean, prestissimo_apple::ContentRating::None);
    assert_eq!(ratings, [explicit, none, clean, explicit]);

    // The queue draws an E after the explicit songs' titles, and only after theirs.
    key(&mut app, KeyCode::Char('9'));
    let drawn = rows(&app, 160, 20);
    let row_of = |name: &str| drawn.iter().find(|r| r.contains(name)).unwrap_or_else(|| panic!("{name} is in the queue:\n{}", drawn.join("\n"))).clone();
    for (i, marked) in [(0, true), (1, false), (2, false), (3, true)] {
        let name = format!("Queued Tune {i}");
        assert_eq!(row_of(&name).contains(&format!("{name} E")), marked, "{}", row_of(&name));
    }

    // A plugin reading the queue hears each rating back, and a song with none has none.
    match act(&mut app, ControlOp::Queue { limit: 10 }) {
        ControlAnswer::Songs { current: Some(0), songs } => {
            let heard: Vec<_> = songs.iter().take(4).map(|s| (s.name.as_str(), s.rating)).collect();
            assert_eq!(
                heard,
                [("Queued Tune 0", Some(SongRating::Explicit)), ("Queued Tune 1", None), ("Queued Tune 2", Some(SongRating::Clean)), ("Queued Tune 3", Some(SongRating::Explicit))]
            );
        }
        other => panic!("{other:?}"),
    }
}

// ---- what every mode shares: one bar, one status line, one key map, one volume ----

/// The screen as rows.
fn rows(app: &Player, w: u16, h: u16) -> Vec<String> {
    screen(app, w, h).chars().collect::<Vec<_>>().chunks(w as usize).map(|r| r.iter().collect()).collect()
}

/// The footer's rows: the rule, the bar, the progress and the status line.
fn footer(app: &Player, w: u16) -> [String; 4] {
    let r = rows(app, w, 20);
    [r[16].clone(), r[17].clone(), r[18].clone(), r[19].clone()]
}

/// Both modes with something playing draw the same bar and the same status row: the same rule,
/// the same state symbol, the same places for the volume, the progress bar and the hints.
#[test]
fn both_modes_with_something_playing_draw_the_same_bar_and_status_rows() {
    let (mut app, seen) = player();
    music(&mut app);
    let apple = footer(&app, 120);
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    let plugin = footer(&app, 120);
    assert!(apple[0].chars().all(|c| c == '─') && plugin[0] == apple[0], "the same rule");
    // The state symbol, the title and the detail, and the volume at the right end, as in Apple
    // Music's own bar.
    assert!(apple[1].starts_with(" ▶ ") && plugin[1].starts_with(" ▶ Chapter 11 · A. Writer · The Book"), "{}\n{}", apple[1], plugin[1]);
    assert!(apple[1].trim_end().ends_with("vol 50%") && plugin[1].trim_end().ends_with("vol 50%"), "{}\n{}", apple[1], plugin[1]);
    // The progress bar, with its times, across the same width.
    let bar = |row: &str| (row.starts_with(" 0:") || row.starts_with(" 2:"), row.trim_end().ends_with(':') || row.trim_end().chars().last().is_some_and(|c| c.is_ascii_digit()), row.contains('━'));
    assert!(bar(&apple[2]).0 && bar(&apple[2]).1 && bar(&apple[2]).2, "{}", apple[2]);
    assert!(bar(&plugin[2]).0 && bar(&plugin[2]).1 && bar(&plugin[2]).2, "{}", plugin[2]);
    assert_eq!(apple[2].chars().count(), plugin[2].chars().count());
    // The status row: the player's hints in both, with the transport keys and quit.
    for hints in [&apple[3], &plugin[3]] {
        assert!(hints.contains("space pause") && hints.contains("q quit") && hints.contains(", settings  ? keys"), "{hints}");
    }
    assert!(plugin[3].starts_with(" enter open  0 Apple Music"), "the plugin's own hints come first: {}", plugin[3]);
    // A message goes on the status line in every mode, and the next key clears it.
    app.set_status("The engine said something");
    assert!(footer(&app, 120)[3].contains("The engine said something"));
    key(&mut app, KeyCode::Char('0'));
    app.set_status("The update check said something");
    assert!(footer(&app, 120)[3].contains("The update check said something"));
    key(&mut app, KeyCode::Char('0'));
    assert!(!footer(&app, 120)[3].contains("said something"));
}

/// The transport keys read the same in every mode, playing or not: one wording for Left and
/// Right, volume and mute kept with nothing playing, and "move" for the arrows on a shelf.
#[test]
fn the_transport_hints_read_the_same_in_both_modes_playing_or_not() {
    let (mut app, seen) = player();
    let apple = footer(&app, 220)[3].clone();
    key(&mut app, KeyCode::Char('0'));
    let plugin = footer(&app, 220)[3].clone();
    for hint in ["space play", "n/p next/prev", "←/→ seek", "+/- volume", "m mute", "q quit"] {
        assert!(apple.contains(hint), "Apple Music: {hint}: {apple}");
        assert!(plugin.contains(hint), "the plugin, nothing playing: {hint}: {plugin}");
    }
    assert!(!plugin.contains("skip"), "{plugin}");
    // On a shelf the arrows move along it, in the plugin's mode as in Apple Music's.
    seen.lock().unwrap().shelf = true;
    let shelf = footer(&app, 220)[3].clone();
    assert!(shelf.contains("←/→ move") && !shelf.contains("seek"), "{shelf}");
    // The hint row has one style and one gap, whichever mode draws it.
    let hint_colour = |app: &Player| -> ratatui::style::Color {
        let area = Rect::new(0, 0, 220, 20);
        let mut buf = Buffer::empty(area);
        crate::ui::draw(&mut buf, area, app);
        let at = (0..220).find(|&x| buf[(x, 19)].symbol() != " ").unwrap_or(0);
        buf[(at, 19)].fg
    };
    let plugin_style = hint_colour(&app);
    key(&mut app, KeyCode::Char('0'));
    let apple_style = hint_colour(&app);
    assert_eq!(plugin_style, apple_style, "the hint row is drawn in one colour in every mode");
}

/// A plugin's notice and its question go through the player's status line.
#[test]
fn a_plugins_notice_and_question_use_the_players_status_line() {
    let (mut app, seen) = player();
    key(&mut app, KeyCode::Char('0'));
    app.note("Downloaded.");
    assert!(footer(&app, 120)[3].contains("Downloaded."));
    key(&mut app, KeyCode::Down);
    assert!(!footer(&app, 120)[3].contains("Downloaded."), "the next key clears it");
    seen.lock().unwrap().question = Some("Remove this book's download?".into());
    // The question is a box over the content, with the plugin's title; the status line holds only
    // its keys.
    let shown = screen(&app, 120, 20);
    assert!(shown.contains("Remove this book's download?") && shown.contains("Fake"), "{shown}");
    let status = footer(&app, 120)[3].clone();
    assert!(!status.contains("Remove this book's download?") && status.trim() == "y yes  any other key no", "{status}");
    // A message does not hide the box that waits for its answer.
    app.set_status("Something else");
    assert!(screen(&app, 120, 20).contains("Remove this book's download?"));
    // The one question key: any key but y is no, which the plugin hears as Esc, and y is yes.
    seen.lock().unwrap().keys.clear();
    key(&mut app, KeyCode::Char('k'));
    assert_eq!(seen.lock().unwrap().keys, [KeyCode::Esc]);
    key(&mut app, KeyCode::Char('y'));
    assert_eq!(seen.lock().unwrap().keys, [KeyCode::Esc, KeyCode::Char('y')]);
}

/// The keys list never opens under a plugin's question, and a question that arrives while the
/// list is open waits: the box that takes the keys is the one drawn on top.
#[test]
fn a_plugins_question_is_never_answered_while_hidden_under_the_keys_list() {
    let (mut app, seen) = player();
    key(&mut app, KeyCode::Char('0'));
    seen.lock().unwrap().question = Some("Remove this book's download?".into());
    seen.lock().unwrap().keys.clear();
    alt(&mut app, '?');
    assert!(!app.keys_open(), "Alt+? waits for the answer");
    key(&mut app, KeyCode::Down);
    assert!(seen.lock().unwrap().keys == [KeyCode::Esc], "an ordinary key still answers no");

    // The list is open first: the question arrives under it and waits.
    seen.lock().unwrap().question = None;
    seen.lock().unwrap().keys.clear();
    alt(&mut app, '?');
    assert!(app.keys_open());
    seen.lock().unwrap().keys.clear();
    seen.lock().unwrap().question = Some("Remove this book's download?".into());
    assert!(app.ask().is_none(), "the hidden question is not the open one");
    key(&mut app, KeyCode::Down);
    assert!(seen.lock().unwrap().keys.is_empty(), "the plugin heard {:?}", seen.lock().unwrap().keys);
    assert!(app.keys_open());
    key(&mut app, KeyCode::Esc);
    assert!(!app.keys_open() && app.ask().is_some(), "the question is back");
}

/// `+`, `-` and `m` are the one volume, from either mode, shown in the bar at once.
#[test]
fn plus_minus_and_m_change_the_one_volume_from_either_mode_with_immediate_feedback() {
    let (mut app, _seen) = player();
    assert_eq!(app.volume_percent(), 50);
    key(&mut app, KeyCode::Char('+'));
    assert_eq!(app.volume_percent(), 55);
    assert!(footer(&app, 120)[1].trim_end().ends_with("vol 55%"));
    assert_eq!(app.engine_mut().take_sent(), [Engine::SetVolume { volume: 0.55 }]);

    key(&mut app, KeyCode::Char('0'));
    assert!(footer(&app, 120)[1].trim_end().ends_with("vol 55%"), "the same volume in the plugin's mode");
    key(&mut app, KeyCode::Char('-'));
    key(&mut app, KeyCode::Char('_'));
    assert_eq!(app.volume_percent(), 45);
    assert!(footer(&app, 120)[1].trim_end().ends_with("vol 45%"), "{}", footer(&app, 120)[1]);
    assert_eq!(app.engine_mut().take_sent(), [Engine::SetVolume { volume: 0.5 }, Engine::SetVolume { volume: 0.45 }], "Apple Music's engine hears it from the plugin's mode");
    key(&mut app, KeyCode::Char('m'));
    assert!(app.muted());
    assert!(footer(&app, 120)[1].trim_end().ends_with("muted (m)"), "{}", footer(&app, 120)[1]);
    assert_eq!(app.engine_mut().take_sent(), [Engine::SetVolume { volume: 0.0 }]);
    // Muted in the plugin's mode is muted in Apple Music's.
    key(&mut app, KeyCode::Char('0'));
    assert!(footer(&app, 120)[1].trim_end().ends_with("muted (m)"));
    key(&mut app, KeyCode::Char('m'));
    assert!(!app.muted() && footer(&app, 120)[1].trim_end().ends_with("vol 45%"));
    assert_eq!(app.engine_mut().take_sent(), [Engine::SetVolume { volume: 0.45 }]);
    // A volume key while muted unmutes, in a plugin's mode too.
    key(&mut app, KeyCode::Char('0'));
    key(&mut app, KeyCode::Char('m'));
    key(&mut app, KeyCode::Char('+'));
    assert!(!app.muted() && app.volume_percent() == 50);
    assert_eq!(app.saved().volume, 0.5);
}

/// Each playback key shows at once in a plugin's mode: the bar redraws with its state, its speed
/// and its volume, and a refusal says so on the status line.
#[test]
fn each_playback_key_gives_visible_feedback_at_once_in_a_plugins_mode() {
    let (mut app, seen) = player();
    seen.lock().unwrap().chapters = true;
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    assert!(footer(&app, 120)[1].starts_with(" ▶ Chapter 11"));
    // Space: the symbol changes in the frame the key made.
    app.take_dirty();
    key(&mut app, KeyCode::Char(' '));
    assert!(app.take_dirty(), "a redraw is due");
    assert!(footer(&app, 120)[1].starts_with(" ‖ Chapter 11"), "{}", footer(&app, 120)[1]);
    key(&mut app, KeyCode::Char(' '));
    assert!(footer(&app, 120)[1].starts_with(" ▶ Chapter 11"));
    // n, p, Left and Right reach the book as its own commands, each with a redraw.
    for (code, command) in [(KeyCode::Char('n'), Command::Next), (KeyCode::Char('p'), Command::Previous), (KeyCode::Left, Command::Back), (KeyCode::Right, Command::Forward)] {
        seen.lock().unwrap().commands.clear();
        app.take_dirty();
        key(&mut app, code);
        assert_eq!(seen.lock().unwrap().commands, [command], "{code:?}");
        assert!(app.take_dirty(), "{code:?} redraws");
    }
    // ] and [ step the speed by a tenth, and the bar names it.
    key(&mut app, KeyCode::Char(']'));
    assert!(footer(&app, 120)[1].trim_end().ends_with("1.1x  vol 50%"), "{}", footer(&app, 120)[1]);
    key(&mut app, KeyCode::Char('['));
    key(&mut app, KeyCode::Char('['));
    assert!(footer(&app, 120)[1].trim_end().ends_with("0.9x  vol 50%"), "{}", footer(&app, 120)[1]);
    // A book that cannot change speed leaves [ and ] unclaimed, and a refusal is on the status line.
    seen.lock().unwrap().chapters = false;
    seen.lock().unwrap().commands.clear();
    key(&mut app, KeyCode::Char(']'));
    assert!(seen.lock().unwrap().commands.is_empty());
    seen.lock().unwrap().refuse = Some("Nothing of Fake is playing.".into());
    key(&mut app, KeyCode::Char('n'));
    assert!(footer(&app, 120)[3].contains("Nothing of Fake is playing."), "{}", footer(&app, 120)[3]);
    // Apple Music's own keys are the same keys: Space and n act on its song, Left seeks 5 s.
    seen.lock().unwrap().refuse = None;
    key(&mut app, KeyCode::Char('0'));
    let id = music(&mut app);
    key(&mut app, KeyCode::Right);
    assert_eq!(app.engine_mut().take_sent(), [Engine::Seek { position: 47.0 }], "{id}");
    key(&mut app, KeyCode::Char('['));
    assert!(app.engine_mut().take_sent().is_empty(), "Apple Music has no speed");
}

/// Ctrl+C asks first in a plugin's mode as anywhere, and a key between cancels.
#[test]
fn the_ctrl_c_guard_works_in_a_plugins_mode_too() {
    let (mut app, _seen) = player();
    key(&mut app, KeyCode::Char('0'));
    let ctrl_c = |app: &mut Player| {
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        app.prepare();
    };
    ctrl_c(&mut app);
    assert!(!app.should_quit());
    assert!(footer(&app, 120)[3].contains("Press Ctrl+C again to quit"), "{}", footer(&app, 120)[3]);
    key(&mut app, KeyCode::Down);
    ctrl_c(&mut app);
    assert!(!app.should_quit(), "a key between cancelled the first");
    ctrl_c(&mut app);
    assert!(app.should_quit());
}

/// The one bar shows what is heard, in every mode. While a book plays, Apple Music's mode shows
/// the book, with none of Apple Music's marks, and Space, n, p and ] reach the book.
#[test]
fn the_bar_shows_the_book_heard_in_apple_musics_mode_and_the_keys_reach_it() {
    let (mut app, seen) = player();
    seen.lock().unwrap().chapters = true;
    music(&mut app);
    key(&mut app, KeyCode::Char('s'));
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    key(&mut app, KeyCode::Char('0'));
    assert!(app.open_plugin_screen().is_none(), "Apple Music's mode is on screen");
    // The bar shows the book's time and progress, so the 4 Hz tick follows the book, not the mode.
    assert!(app.wants_tick(), "the book plays, so its time moves");
    app.take_dirty();
    app.on_tick(Instant::now());
    assert!(app.take_dirty(), "a tick redraws the bar for the book");
    let bar = footer(&app, 120);
    assert!(bar[1].starts_with(" ▶ Chapter 11"), "{}", bar[1]);
    assert!(!bar[1].contains("autoplay") && !bar[1].contains("shuffle"), "{}", bar[1]);
    let hints = footer(&app, 200)[3].clone();
    assert!(hints.contains("n/p chapter") && hints.contains("[/] speed") && hints.contains("space pause"), "{hints}");
    // Space pauses the book and nothing reaches the engine.
    app.engine_mut().take_sent();
    seen.lock().unwrap().commands.clear();
    key(&mut app, KeyCode::Char(' '));
    assert_eq!(seen.lock().unwrap().commands, [Command::PlayPause]);
    assert!(app.engine_mut().take_sent().is_empty());
    assert!(footer(&app, 120)[1].starts_with(" ‖ Chapter 11"), "{}", footer(&app, 120)[1]);
    assert!(footer(&app, 120)[3].contains("space play"), "{}", footer(&app, 120)[3]);
    assert!(!app.wants_tick(), "no timer once the book is paused");
    // The same with the book paused: n, p and ] still reach it.
    seen.lock().unwrap().commands.clear();
    key(&mut app, KeyCode::Char('n'));
    key(&mut app, KeyCode::Char(']'));
    assert_eq!(seen.lock().unwrap().commands, [Command::Next, Command::Speed(1.1)]);
    key(&mut app, KeyCode::Char(' '));
    assert!(footer(&app, 120)[1].starts_with(" ▶ Chapter 11"), "{}", footer(&app, 120)[1]);
    assert!(app.engine_mut().take_sent().is_empty());
}

/// Starting a song in Apple Music pauses the book and the bar shows the song in both modes; in the
/// plugin's mode Apple Music's marks show and Space pauses Apple Music.
#[test]
fn a_song_started_is_heard_and_shown_in_both_modes() {
    let (mut app, seen) = player();
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    key(&mut app, KeyCode::Char('0'));
    music(&mut app);
    assert!(!seen.lock().unwrap().playing, "the book was paused");
    assert!(!footer(&app, 120)[1].contains("Chapter 11"), "{}", footer(&app, 120)[1]);
    assert!(footer(&app, 120)[1].starts_with(" ▶ "), "{}", footer(&app, 120)[1]);
    key(&mut app, KeyCode::Char('s'));
    key(&mut app, KeyCode::Char('0'));
    assert!(app.open_plugin_screen().is_some());
    let bar = footer(&app, 120);
    assert!(bar[1].starts_with(" ▶ ") && !bar[1].contains("Chapter 11"), "{}", bar[1]);
    assert!(bar[1].contains("shuffle"), "Apple Music's mark in the plugin's mode: {}", bar[1]);
    app.engine_mut().take_sent();
    key(&mut app, KeyCode::Char(' '));
    assert_eq!(app.engine_mut().take_sent(), [Engine::Pause]);
    assert!(footer(&app, 120)[1].starts_with(" ‖ "), "{}", footer(&app, 120)[1]);
}

/// With nothing held and nothing queued, Space in a plugin's mode still reaches that plugin, and
/// the bar says nothing plays.
#[test]
fn with_nothing_heard_space_in_a_plugins_mode_reaches_that_plugin() {
    let (mut app, seen) = player();
    key(&mut app, KeyCode::Char('0'));
    assert!(footer(&app, 120)[1].contains("Nothing playing"), "{}", footer(&app, 120)[1]);
    key(&mut app, KeyCode::Char(' '));
    assert_eq!(seen.lock().unwrap().commands, [Command::PlayPause]);
    assert!(app.engine_mut().take_sent().is_empty());
}

/// The shared bar, status line and keys cost no more than a frame at the largest library: 1,000
/// of each playback key in each mode over 50,000 songs, each with the frame drawn.
#[test]
fn the_shared_bar_and_keys_stay_within_a_frame_over_50000_songs() {
    let (mut app, seen) = player_with(50_000, 1);
    app.set_rows(50);
    seen.lock().unwrap().chapters = true;
    music(&mut app);
    key(&mut app, KeyCode::Char('0'));
    says(&mut app, &seen, "take");
    let area = Rect::new(0, 0, 200, 60);
    let mut buf = Buffer::empty(area);
    let _budget = crate::budget_lock();
    let mut worst = Duration::ZERO;
    for mode in 0..2 {
        for n in 0..1000 {
            let code = [KeyCode::Char('+'), KeyCode::Char('-'), KeyCode::Char('m'), KeyCode::Char('m'), KeyCode::Char(' '), KeyCode::Char(' '), KeyCode::Right, KeyCode::Left][n % 8];
            let t = Instant::now();
            key(&mut app, code);
            buf.reset();
            crate::ui::draw(&mut buf, area, &app);
            worst = worst.max(t.elapsed());
        }
        if mode == 0 {
            key(&mut app, KeyCode::Char('0'));
        }
    }
    // The book heard, with Apple Music's mode on screen.
    assert!(app.open_plugin_screen().is_none() && app.heard().is_some());
    for n in 0..1000 {
        let code = [KeyCode::Char('+'), KeyCode::Char('-'), KeyCode::Char(' '), KeyCode::Char(' '), KeyCode::Char(']'), KeyCode::Char('['), KeyCode::Right, KeyCode::Left][n % 8];
        let t = Instant::now();
        key(&mut app, code);
        buf.reset();
        crate::ui::draw(&mut buf, area, &app);
        worst = worst.max(t.elapsed());
    }
    eprintln!("worst shared key plus frame over 50,000 songs, both modes and the book heard: {worst:?}");
    assert!(worst < Duration::from_millis(16), "{worst:?}");
}

/// A live broadcast has no shuffle, repeat or Autoplay, and Autoplay is not named while repeat is
/// on or a station plays.
#[test]
fn a_live_broadcast_shows_no_queue_marks() {
    let (mut app, _seen) = player();
    let id = music(&mut app);
    key(&mut app, KeyCode::Char('s'));
    key(&mut app, KeyCode::Char('r'));
    let bar = footer(&app, 120)[1].clone();
    assert!(bar.contains("shuffle") && bar.contains("repeat all") && !bar.contains("autoplay"), "{bar}");
    app.pages.live.insert(id);
    let bar = footer(&app, 120)[1].clone();
    assert!(!bar.contains("shuffle") && !bar.contains("repeat") && !bar.contains("autoplay"), "a live broadcast: {bar}");
    key(&mut app, KeyCode::Char('r'));
    key(&mut app, KeyCode::Char('r'));
    let bar = footer(&app, 120)[1].clone();
    assert!(!bar.contains("autoplay"), "no Autoplay for a live broadcast: {bar}");
}
