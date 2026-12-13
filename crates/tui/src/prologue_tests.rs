use super::*;
use crate::inbox::{inbox, Update};
use crate::{FakeCatalog, RecordingEngine, Saved, View};
use prestissimo_protocol::{Command, Event as EngineEvent};
use ratatui::{buffer::Buffer, layout::Rect};
use std::time::Duration;

type Player = App<FakeCatalog, RecordingEngine>;

fn player() -> (Player, mpsc::Receiver<(u64, Request)>) {
    let saved = Saved { view: View::Songs, ..Saved::default() };
    let mut app = App::new(FakeCatalog::demo(4), RecordingEngine::default(), saved);
    app.set_rows(10);
    app.engine_mut().take_sent();
    let (tx, rx) = mpsc::channel();
    app.prologue.worker = Some(tx);
    (app, rx)
}

fn key(app: &mut Player, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    app.prepare();
}

fn book(now: Instant) -> Media {
    let mut media = Media::default();
    media.update(0, 0, "Prologue", now);
    media.update(2, 1, "The Book", now);
    media.update(2, 2, "Chapter Ten", now);
    media.update(2, 0, "A. Writer", now);
    media.update(2, 3, "480.00", now);
    media.update(0, 1, "1,1.5,62.5", now);
    media.update(0, 2, "0.384", now);
    media
}

fn connected(generation: u64, media: Media) -> Event {
    Event { generation, screen: Screen::Connected { phone: "Phone".into(), media, message: String::new() } }
}

#[test]
fn playback_uses_the_reported_timeline_and_rate() {
    let t = Instant::now();
    let mut media = book(t);
    let track = media.track.as_ref().unwrap();
    assert_eq!(track.position(t + Duration::from_secs(5)), 70.0);
    assert_eq!(track.position(t + Duration::from_secs(600)), 480.0);
    assert_eq!(track.volume, Some(38));
    for bad in ["1,1.0", "1,2.0,NaN", "0,inf,3", "1,1,-4", "1,2,3,4", "x,1,32"] {
        media.update(0, 1, bad, t);
    }
    assert_eq!(media.track.as_ref().unwrap().position(t), 62.5);
    media.update(0, 1, "0,0.0,10.125", t);
    let track = media.track.unwrap();
    assert!(!track.playing());
    assert_eq!(track.position(t + Duration::from_secs(60)), 10.125);
}

#[test]
fn truncated_notifications_read_full_values_only_for_the_current_player() {
    let now = Instant::now();
    let mut media = Media::default();
    assert!(!media.notification(&[0, 0], now, |_, _| panic!()));
    assert!(!media.notification(&[2, 2, 1], now, |_, _| panic!("other player's metadata")));
    assert!(media.notification(b"\x00\x00\x00Prologue", now, |_, _| panic!()));
    assert!(media.notification(b"\x02\x02\x01Chapter", now, |entity, attribute| {
        assert_eq!((entity, attribute), (2, 2));
        Some(b"Chapter Eleven".to_vec())
    }));
    assert_eq!(media.track.as_ref().unwrap().title, "Chapter Eleven");
    assert!(media.notification(b"\x00\x01\x001,1.0,80", now, |_, _| panic!()));
    assert!(!media.notification(b"\x00\x01\x011,1.0,3", now, |_, _| None));
    assert_eq!(media.track.as_ref().unwrap().position(now), 80.0);
    assert!(media.notification(b"\x00\x00\x01Prologue", now, |_, _| None));
    assert!(media.track.is_none(), "a prefix is insufficient to identify the active app");
}

#[test]
fn changes_of_player_clear_the_book_and_block_unrelated_media() {
    let t = Instant::now();
    let mut media = book(t);
    media.update(0, 0, "Another Player", t);
    media.update(2, 2, "Private title", t);
    media.update(0, 1, "1,1.0,56", t);
    assert!(media.track.is_none());
    assert!(media.command(Button::Media(MediaKey::PlayPause)).is_err());
    media.update(0, 0, "Prologue Radio", t);
    assert!(media.track.is_none());
    media.update(0, 0, "PROLOGUE", t);
    let track = media.track.as_ref().unwrap();
    assert!(!track.playing());
    assert_eq!(track.position(t), 0.0);
    assert_eq!(track.label(), "Prologue");
    media.update(2, 2, "Chapter\nTen\u{1b}", t);
    media.update(0, 0, "Prologue", t);
    assert_eq!(media.track.unwrap().title, "ChapterTen");
}

#[test]
fn skip_is_relative_and_transport_respects_phone_capabilities() {
    let mut media = book(Instant::now());
    let play = Button::Media(MediaKey::Play);
    let toggle = Button::Media(MediaKey::PlayPause);
    assert_eq!(media.command(play), Ok(None));
    assert_eq!(media.command(toggle), Ok(Some(2)));
    assert_eq!(media.command(Button::Media(MediaKey::Next)), Ok(Some(9)));
    assert_eq!(media.command(Button::Media(MediaKey::Previous)), Ok(Some(10)));
    assert_eq!(media.command(Button::Louder), Ok(Some(5)));
    assert_eq!(media.command(Button::Quieter), Ok(Some(6)));
    media.supported = Some(vec![0, 1, 3, 4]);
    assert_eq!(media.command(toggle), Ok(Some(1)));
    assert!(media.command(Button::Media(MediaKey::Next)).is_err());
    media.update(0, 1, "0,0.0,0", Instant::now());
    assert_eq!(media.command(toggle), Ok(Some(0)));
    assert_eq!(media.command(Button::Media(MediaKey::Stop)), Ok(None));
}

#[test]
fn plain_zero_is_search_text_and_alt_zero_returns_to_the_same_search() {
    let (mut app, rx) = player();
    for c in "/2001".chars() {
        key(&mut app, KeyCode::Char(c));
    }
    assert_eq!(app.search_query(), "2001");
    assert!(rx.try_recv().is_err());
    app.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT));
    assert!(matches!(rx.try_recv(), Ok((_, Request::Discover))));
    assert!(!app.search_focused());
    key(&mut app, KeyCode::Esc);
    assert!(matches!(rx.try_recv(), Ok((_, Request::Close))));
    assert!(app.search_focused());
    assert_eq!(app.search_query(), "2001");
    app.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT));
    key(&mut app, KeyCode::Char('5'));
    assert_eq!(app.view(), View::Songs);
}

#[test]
fn failed_and_cancelled_connections_leave_the_live_queue_alone() {
    let (mut app, rx) = player();
    key(&mut app, KeyCode::Enter);
    let music = app.now_playing().unwrap();
    app.engine_mut().take_sent();
    key(&mut app, KeyCode::Char('0'));
    let (id, Request::Discover) = rx.try_recv().unwrap() else { panic!() };
    app.prologue_update(Event { generation: id, screen: Screen::Phones { names: vec!["A".into(), "B".into()], selected: 0 } });
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert!(matches!(rx.try_recv(), Ok((g, Request::Connect(1))) if g == id));
    app.prologue_update(Event { generation: id, screen: Screen::Failed("No response".into()) });
    key(&mut app, KeyCode::Char('r'));
    assert!(matches!(rx.try_recv(), Ok((g, Request::Discover)) if g != id));
    app.prologue_update(connected(id, book(Instant::now())));
    assert!(matches!(app.prologue.screen, Some(Screen::Searching)));
    key(&mut app, KeyCode::Esc);
    app.prologue_update(connected(id, book(Instant::now())));
    assert!(!app.prologue.open());
    assert_eq!(app.now_playing().unwrap(), music);
    assert!(app.engine_mut().take_sent().is_empty());
}

#[test]
fn phone_overrides_media_keys_and_now_playing_without_replacing_music() {
    let (mut app, rx) = player();
    let (tx, events) = inbox();
    app.set_inbox(events);
    key(&mut app, KeyCode::Enter);
    let id = app.current_id().unwrap().to_owned();
    let playing = EngineEvent::Playing { catalog_id: id.clone(), position: 42.0, duration: 200.0, first_audio_ms: None };
    app.on_engine_event(playing.clone());
    let queue = app.handle_control(ControlRequest::Queue { limit: 10 });
    app.engine_mut().take_sent();
    app.open_prologue();
    let (generation, _) = rx.try_recv().unwrap();
    tx.send(Update::Prologue(Box::new(connected(generation, Media::default()))));
    app.poll_inbox();
    assert_eq!(app.engine_mut().take_sent(), [Command::Stop]);
    assert!(app.now_playing().is_none());
    assert!(matches!(app.handle_control(ControlRequest::Resume), ControlResponse::Error { .. }));
    tx.send(Update::Prologue(Box::new(connected(generation, book(Instant::now())))));
    app.poll_inbox();
    app.on_engine_event(playing);
    app.on_engine_event(EngineEvent::Ended { catalog_id: id.clone() });
    assert_eq!(app.player().state, PlayState::Paused);
    assert_eq!(app.handle_control(ControlRequest::Queue { limit: 10 }), queue);
    let now = app.now_playing().unwrap();
    assert!(now.song.catalog_id.is_none());
    assert_eq!(now.song.name, "Chapter Ten");
    assert_eq!(now.song.album, "The Book");
    assert_eq!(now.song.duration_ms, 480_000);
    assert_eq!(now.state, "playing");
    assert!(app.wants_tick());
    assert!(matches!(app.handle_control(ControlRequest::Seek { seconds: 90.0 }), ControlResponse::Error { .. }));
    assert_eq!(app.handle_control(ControlRequest::Pause), ControlResponse::Ok);
    app.handle_media_key(MediaKey::Next);
    key(&mut app, KeyCode::Left);
    key(&mut app, KeyCode::Char('+'));
    for expected in [MediaKey::Pause, MediaKey::Next, MediaKey::Previous] {
        assert!(matches!(rx.try_recv(), Ok((g, Request::Press(Button::Media(key)))) if key == expected && g == generation));
    }
    assert!(matches!(rx.try_recv(), Ok((_, Request::Press(Button::Louder)))));
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.now_playing().unwrap().position, 42.0);
    assert!(app.engine_mut().take_sent().is_empty());
    key(&mut app, KeyCode::Char(' '));
    assert!(app.engine_mut().take_sent().contains(&Command::Play { catalog_id: id, position: Some(42.0) }));
}

#[test]
fn a_station_answer_cannot_start_playing_over_the_phone() {
    use prestissimo_apple::{browse::Station, Song};
    let (mut app, rx) = player();
    app.set_browse_source(|_| {});
    app.start_station(Station { id: "radio".into(), ..Station::default() });
    app.open_prologue();
    let (id, _) = rx.try_recv().unwrap();
    app.prologue_update(connected(id, Media::default()));
    app.station_songs("radio".into(), vec![Song { catalog_id: Some("later".into()), ..Song::default() }]);
    assert!(app.queue().is_empty());
    assert!(app.engine_mut().take_sent().is_empty());
}

#[test]
fn a_phone_only_start_defers_apple_pages_and_warm_up_until_exit() {
    let (mut app, rx) = player();
    app.go_to(View::Home);
    app.open_prologue();
    let (id, _) = rx.try_recv().unwrap();
    let (pages, fetched) = mpsc::channel();
    app.set_browse_source(move |page| pages.send(page).unwrap());
    app.enable_auto_warm();
    app.enable_highlight_prefetch();
    app.prepare();
    assert!(fetched.try_recv().is_err());
    assert!(app.engine_mut().take_sent().is_empty());
    app.prologue_update(Event { generation: id, screen: Screen::Failed("Pair the phone".into()) });
    key(&mut app, KeyCode::Char('b'));
    assert!(matches!(rx.try_recv(), Ok((_, Request::BluetoothSettings))));
    key(&mut app, KeyCode::Esc);
    assert!(fetched.try_recv().is_ok());
    assert!(app.engine_mut().take_sent().iter().any(|cmd| matches!(cmd, Command::Warm { .. })));
}

#[test]
fn the_picker_keeps_the_selected_phone_visible_and_explains_audio_routing() {
    let (mut app, rx) = player();
    app.open_prologue();
    let (generation, _) = rx.try_recv().unwrap();
    let names = (1..=16).map(|n| format!("Phone {n}")).collect();
    app.prologue_update(Event { generation, screen: Screen::Phones { names, selected: 15 } });
    for (width, height) in [(24, 8), (48, 10), (90, 18)] {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        crate::ui::draw(&mut buf, area, &app);
        let text: String = buf.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("Phone 16"));
        if width >= 48 {
            assert!(text.contains("All phone audio"));
        }
    }
}

#[test]
fn the_phone_panel_fits_small_terminals_and_distinguishes_book_and_chapter() {
    let (mut app, rx) = player();
    app.open_prologue();
    let (id, _) = rx.try_recv().unwrap();
    app.prologue_update(connected(id, book(Instant::now())));
    for (w, h) in [(0, 0), (22, 8), (24, 8), (24, 9), (27, 11), (88, 18)] {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        assert!(crate::ui::draw(&mut buf, area, &app).is_none());
        if w >= 24 {
            let text: String = buf.content.iter().map(|cell| cell.symbol()).collect();
            for part in ["Prologue", "The Book", "Chapter Ten", "8:00"] {
                assert!(text.contains(part), "{w}x{h} missing {part}");
            }
        }
    }
}
