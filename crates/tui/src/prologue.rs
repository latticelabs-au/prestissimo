//! Listen through Prologue on the phone. Its player owns the position, including
//! chapter offsets, smart rewind and cloud sync. Only the current timeline crosses
//! Bluetooth. It must never become a catalog song or go through the Apple engine.

use super::{App, Catalog, EngineLink, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, PlayState};
use crate::inbox::{MediaKey, Notifier};
use prestissimo_protocol::control::{ControlRequest, ControlResponse, NowPlaying, SongInfo};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;

#[cfg(windows)]
#[path = "prologue_windows.rs"]
mod platform;

#[cfg(test)]
#[path = "prologue_tests.rs"]
mod tests;

#[derive(Clone, Debug, Default)]
pub(crate) struct Track {
    pub title: String,
    pub album: String,
    pub artist: String,
    pub duration: f64,
    pub volume: Option<u8>,
    pub rate: f64,
    elapsed: f64,
    started: Option<Instant>,
}

impl Track {
    pub fn playing(&self) -> bool {
        self.started.is_some()
    }

    pub fn position(&self, now: Instant) -> f64 {
        let advance = self.started.map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64() * self.rate);
        let seconds = self.elapsed + advance;
        if self.duration > 0.0 {
            seconds.min(self.duration)
        } else {
            seconds
        }
    }

    pub fn label(&self) -> &str {
        if !self.title.is_empty() {
            &self.title
        } else if !self.album.is_empty() {
            &self.album
        } else {
            "Prologue"
        }
    }
}

/// The track is present only while the iPhone identifies Prologue as its
/// current player. Never reuse metadata received for another app.
#[derive(Clone, Debug, Default)]
pub(crate) struct Media {
    pub track: Option<Track>,
    supported: Option<Vec<u8>>,
}

impl Media {
    /// Decode an AMS Entity Update notification. A truncated player name
    /// cannot authorize controls, and half a timestamp is not a position.
    fn notification(&mut self, bytes: &[u8], now: Instant, read_full: impl FnOnce(u8, u8) -> Option<Vec<u8>>) -> bool {
        let &[entity, attribute, flags, ref data @ ..] = bytes else { return false };
        let player_name = (entity, attribute) == (0, 0);
        if !player_name && self.track.is_none() {
            return false;
        }
        let full = if flags & 1 != 0 {
            match read_full(entity, attribute) {
                Some(bytes) => Some(bytes),
                None if player_name => {
                    self.track = None;
                    return true;
                }
                None if entity == 2 && attribute < 3 => None,
                None => return false,
            }
        } else {
            None
        };
        self.update(entity, attribute, &String::from_utf8_lossy(full.as_deref().unwrap_or(data)), now);
        true
    }

    fn update(&mut self, entity: u8, attribute: u8, value: &str, now: Instant) {
        let number = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0);
        if (entity, attribute) == (0, 0) {
            let name = value.trim().to_ascii_lowercase();
            if matches!(name.as_str(), "prologue" | "prologue: audiobook player" | "prologue audiobook player") {
                self.track.get_or_insert_default();
            } else {
                self.track = None;
            }
            return;
        }
        let Some(track) = self.track.as_mut() else { return };
        match (entity, attribute) {
            (0, 1) => {
                let mut fields = value.split(',');
                let (Some(state), Some(rate), Some(seconds), None) = (fields.next(), fields.next(), fields.next(), fields.next()) else {
                    return;
                };
                let (Some(rate), Some(elapsed)) = (number(rate), number(seconds)) else { return };
                if !matches!(state, "0" | "1" | "2" | "3") {
                    return;
                }
                track.elapsed = elapsed;
                track.rate = rate;
                track.started = (state == "1" && rate > 0.0).then_some(now);
            }
            (0, 2) => track.volume = number(value).map(|v| (v.min(1.0) * 100.0).round() as u8),
            (2, 0) => track.artist = display_text(value),
            (2, 1) => track.album = display_text(value),
            (2, 2) => track.title = display_text(value),
            (2, 3) => track.duration = number(value).unwrap_or_default(),
            _ => {}
        }
    }

    /// Only control the Prologue session. In particular, do not start whichever
    /// other app happened to have the iPhone's Now Playing focus.
    fn command(&self, button: Button) -> Result<Option<u8>, &'static str> {
        let playing = self.track.as_ref().ok_or("Start a book in Prologue on your phone first.")?.playing();
        let supports = |id| self.supported.as_ref().is_none_or(|commands| commands.contains(&id));
        let id = match button {
            Button::Media(MediaKey::Play) if playing => return Ok(None),
            Button::Media(MediaKey::Pause | MediaKey::Stop) if !playing => return Ok(None),
            Button::Media(MediaKey::Play) => 0,
            Button::Media(MediaKey::Pause | MediaKey::Stop) => 1,
            Button::Media(MediaKey::PlayPause) if supports(2) => 2,
            Button::Media(MediaKey::PlayPause) => u8::from(playing),
            Button::Media(MediaKey::Next) => 9,
            Button::Media(MediaKey::Previous) => 10,
            Button::Louder => 5,
            Button::Quieter => 6,
        };
        if supports(id) {
            Ok(Some(id))
        } else {
            Err("Prologue is not offering that control on this phone.")
        }
    }
}

fn display_text(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).take(512).collect()
}

#[derive(Clone, Copy, Debug)]
enum Button {
    Media(MediaKey),
    Louder,
    Quieter,
}

#[derive(Debug)]
pub(crate) enum Screen {
    Searching,
    Phones { names: Vec<String>, selected: usize },
    Connecting(String),
    Connected { phone: String, media: Media, message: String },
    Failed(String),
}

#[derive(Debug)]
pub struct Event {
    generation: u64,
    screen: Screen,
}

// WinRT events and keyboard input go through the audio worker. A late
// notification from an earlier connection must never control a new phone.
#[derive(Debug)]
enum Request {
    Discover,
    BluetoothSettings,
    Connect(usize),
    Press(Button),
    Controls(Box<Media>, String),
    Started(Result<(), String>),
    Opened(Result<(), String>),
    AudioChanged,
    Close,
    Quit,
}

type Sender = mpsc::Sender<(u64, Request)>;

#[derive(Default)]
pub(crate) struct Prologue {
    pub screen: Option<Screen>,
    pub notice: Option<String>,
    notifier: Option<Notifier>,
    worker: Option<Sender>,
    generation: Arc<AtomicU64>,
}

impl Prologue {
    pub fn open(&self) -> bool {
        self.screen.is_some()
    }

    pub fn connected(&self) -> bool {
        matches!(self.screen, Some(Screen::Connected { .. }))
    }

    fn track(&self) -> Option<&Track> {
        match self.screen.as_ref()? {
            Screen::Connected { media, .. } => media.track.as_ref(),
            _ => None,
        }
    }

    pub fn playing(&self) -> bool {
        self.track().is_some_and(Track::playing)
    }

    pub fn now_playing(&self, now: Instant) -> Option<NowPlaying> {
        let track = self.track()?;
        Some(NowPlaying {
            song: SongInfo {
                name: track.label().to_owned(),
                album: track.album.clone(),
                artist: track.artist.clone(),
                duration_ms: (track.duration * 1000.0) as u32,
                ..SongInfo::default()
            },
            state: if track.playing() { "playing" } else { "paused" }.into(),
            position: track.position(now),
            duration: track.duration,
            volume_percent: track.volume.unwrap_or_default(),
        })
    }

    fn post(&self, request: Request) -> bool {
        self.worker.as_ref().is_some_and(|tx| tx.send((self.generation.load(Ordering::Acquire), request)).is_ok())
    }

    fn discover(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.notice = None;
        self.screen = Some(Screen::Searching);
        #[cfg(windows)]
        if self.worker.is_none() {
            if let Some(n) = self.notifier.clone() {
                self.worker = platform::start(n, self.generation.clone()).ok();
            }
        }
        if !self.post(Request::Discover) {
            self.worker = None;
            self.screen = Some(Screen::Failed("Bluetooth playback is unavailable. Press r to retry on Windows.".into()));
        }
    }

    fn close(&mut self) {
        if self.screen.take().is_some() {
            self.generation.fetch_add(1, Ordering::AcqRel);
            self.post(Request::Close);
            self.notice = None;
        }
    }

    fn press(&mut self, button: Button) -> Result<(), String> {
        let Some(Screen::Connected { media, .. }) = self.screen.as_ref() else {
            return Err("Connect your phone first.".into());
        };
        if media.command(button)?.is_none() {
            return Ok(());
        }
        if !self.post(Request::Press(button)) {
            return Err("The phone connection ended. Press r to reconnect.".into());
        }
        Ok(())
    }
}

impl Drop for Prologue {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.post(Request::Quit);
    }
}

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// Set up the lazy worker. Merely opening the music player touches no Bluetooth devices.
    pub fn enable_prologue(&mut self, notifier: Notifier) {
        self.prologue.notifier = Some(notifier);
    }

    pub fn open_prologue(&mut self) {
        self.sidebar.focused = false;
        self.prologue.discover();
        self.dirty = true;
    }

    fn close_prologue(&mut self) {
        self.prologue.close();
        if self.browse.is_some() {
            self.request_open_pages();
        }
    }

    pub(super) fn prologue_update(&mut self, event: Event) {
        if event.generation != self.prologue.generation.load(Ordering::Acquire) || !self.prologue.open() {
            return;
        }
        if matches!(event.screen, Screen::Connected { .. }) && !self.prologue.connected() {
            // Do not interrupt music on a failed connection. Stop a pending
            // load or a live stream, keeping the queue and the resume point.
            if self.player.state != PlayState::Stopped && self.player.hold != super::Hold::Released {
                self.release_track();
            }
            self.autoplay_resume = false;
            self.suspend_station();
        }
        self.prologue.notice = None;
        self.prologue.screen = Some(event.screen);
        self.dirty = true;
    }

    pub(super) fn prologue_button(&mut self, key: MediaKey) {
        self.prologue.notice = self.prologue.press(Button::Media(key)).err();
        self.dirty = true;
    }

    pub(super) fn prologue_control(&mut self, request: ControlRequest) -> ControlResponse {
        use ControlRequest as Req;
        let key = match request {
            Req::Resume => MediaKey::Play,
            Req::Pause => MediaKey::Pause,
            Req::TogglePause => MediaKey::PlayPause,
            Req::Next => MediaKey::Next,
            Req::Previous => MediaKey::Previous,
            Req::Seek { .. } => return ControlResponse::Error { message: "Prologue supports relative skips only.".into() },
            Req::SetVolume { .. } => {
                return ControlResponse::Error { message: "Adjust the Prologue volume on your phone or with + and -.".into() }
            }
            _ => return ControlResponse::Error { message: "Leave Prologue with Esc to control Apple Music.".into() },
        };
        match self.prologue.press(Button::Media(key)) {
            Ok(()) => ControlResponse::Ok,
            Err(message) => ControlResponse::Error { message },
        }
    }

    pub(super) fn prologue_key(&mut self, key: KeyEvent) -> bool {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl || (alt && !matches!(key.code, KeyCode::Char('0'..='9'))) {
            return true;
        }
        self.dirty = true;
        self.prologue.notice = None;
        match key.code {
            KeyCode::Char('q') => self.quit(),
            KeyCode::Char('0' | 'r' | 'b') if key.kind == KeyEventKind::Repeat => {}
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('0') => self.close_prologue(),
            KeyCode::Char(c @ '1'..='9') => {
                self.close_prologue();
                self.go_to(super::View::ALL[(c as u8 - b'1') as usize]);
            }
            KeyCode::Char('/' | ',') => {
                self.close_prologue();
                self.search.focused = false;
                return false;
            }
            KeyCode::Char('b') if matches!(self.prologue.screen, Some(Screen::Phones { .. } | Screen::Failed(_))) => {
                self.prologue.post(Request::BluetoothSettings);
            }
            KeyCode::Char('r') | KeyCode::Enter if matches!(self.prologue.screen, Some(Screen::Failed(_))) => self.open_prologue(),
            KeyCode::Char('r') if !matches!(self.prologue.screen, Some(Screen::Searching | Screen::Connecting(_))) => self.open_prologue(),
            KeyCode::Down | KeyCode::Up | KeyCode::Char('j' | 'k') => {
                if let Some(Screen::Phones { names, selected }) = &mut self.prologue.screen {
                    if matches!(key.code, KeyCode::Up | KeyCode::Char('k')) {
                        *selected = selected.saturating_sub(1);
                    } else {
                        *selected = (*selected + 1).min(names.len().saturating_sub(1));
                    }
                }
            }
            KeyCode::Enter => {
                if let Some(Screen::Phones { names, selected }) = &self.prologue.screen {
                    let index = *selected;
                    let name = names[index].clone();
                    self.prologue.screen = Some(Screen::Connecting(name));
                    if !self.prologue.post(Request::Connect(index)) {
                        self.prologue.screen = Some(Screen::Failed("Press r to reconnect.".into()));
                    }
                }
            }
            KeyCode::Char(' ') if key.kind != KeyEventKind::Repeat => self.prologue_button(MediaKey::PlayPause),
            KeyCode::Left | KeyCode::Char('p') => self.prologue_button(MediaKey::Previous),
            KeyCode::Right | KeyCode::Char('n') => self.prologue_button(MediaKey::Next),
            KeyCode::Char('+' | '=' | '-' | '_') => {
                let button = if matches!(key.code, KeyCode::Char('+' | '=')) { Button::Louder } else { Button::Quieter };
                self.prologue.notice = self.prologue.press(button).err();
            }
            _ => {}
        }
        true
    }
}
