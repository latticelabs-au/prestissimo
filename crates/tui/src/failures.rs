//! Telling the user of a failure that nobody may be looking at.
//!
//! The player runs in the background, so an error can come with no window open: the engine
//! failing, a sign-in Apple refuses, a plugin that stops. Each reaches the status line, where a
//! window that attaches later reads it (the engine's lasting words stay there until the user acts,
//! see [`App::problem`]). Each also goes to the failure notice the player set
//! ([`App::set_failure_notice`]), with whether a window is attached: the player's notice writes
//! `headless.log` and asks the icon by the clock for a balloon, which the icon shows once per cause
//! and only while no window is attached (see [`crate::media_keys::Balloons`]).
//!
//! The words are the ones the status line has (the engine's own, a plugin's own, and the shared
//! sentences of [`prestissimo_protocol::failure`] for a program that could not load), so a balloon,
//! the window, `prestissimo-mcp` and the installer say the same thing. Nothing here waits or polls: a
//! failure is told as it comes, and nothing happens while nothing fails.
//!
//! This module is a child of crate::app (declared there), so its `impl App` block reaches the
//! app's private state the way app.rs itself does.

use super::App;
use crate::catalog::Catalog;
use crate::engine::EngineLink;

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// What says a failure out loud for a player that nobody may be looking at: it is called with
    /// the failure's sentence, and whether a window is attached to read it on the status line.
    /// Every failure is passed on, a repeat of one too: the notice decides what to do with it (the
    /// log keeps each, the balloon is shown once per cause). The player sets it; an app with none
    /// (a test's) tells no one.
    pub fn set_failure_notice(&mut self, notice: impl FnMut(&str, bool) + 'static) {
        self.failure_notice = Some(Box::new(notice));
    }

    /// A failure that stops the engine, a sign-in or a plugin from working, said out loud: `text`
    /// goes to the failure notice with whether a window is attached. The status line has it
    /// already, or has it as the caller sets it.
    pub(super) fn tell_failure(&mut self, text: &str) {
        let window = self.window;
        if let Some(notice) = self.failure_notice.as_mut() {
            notice(text, window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::FakeCatalog;
    use crate::engine::RecordingEngine;
    use crate::inbox::{inbox, Notifier, Update};
    use crate::signin::Finished;
    use crate::state::Saved;
    use prestissimo_apple::Song;
    use prestissimo_protocol::control::{ControlRequest, ControlResponse, SongInfo};
    use prestissimo_protocol::Event;
    use std::cell::RefCell;
    use std::rc::Rc;

    type TestApp = App<FakeCatalog, RecordingEngine>;
    type Told = Rc<RefCell<Vec<(String, bool)>>>;

    /// A player with no window, as `prestissimo --headless` starts, whose failure notice writes
    /// what it is told to the list returned.
    fn headless() -> (TestApp, Notifier, Told) {
        let catalog = FakeCatalog::new((0..3).map(|i| Song { catalog_id: Some(format!("c{i}")), name: format!("Song {i:03}"), duration_ms: 200_000, ..Default::default() }).collect());
        let mut app = App::new(catalog, RecordingEngine::default(), Saved::default());
        let (n, inbox) = inbox();
        app.set_inbox(inbox);
        app.set_headless();
        let told: Told = Rc::default();
        let sink = told.clone();
        app.set_failure_notice(move |text, window| sink.borrow_mut().push((text.to_owned(), window)));
        (app, n, told)
    }

    fn play_c0(app: &mut TestApp) {
        let songs = (0..3).map(|i| SongInfo { catalog_id: Some(format!("c{i}")), name: format!("Song {i:03}"), duration_ms: 200_000, ..Default::default() }).collect();
        assert_eq!(app.handle_control(ControlRequest::Play { songs, start: 0 }), ControlResponse::Ok);
        app.on_engine_event(Event::Playing { catalog_id: "c0".into(), position: 0.0, duration: 200.0, first_audio_ms: None });
    }

    fn fatal(message: &str) -> Event {
        Event::Error { catalog_id: None, message: message.into(), fatal: true }
    }

    /// The engine failing with no window open is told, in its own words, with no window attached;
    /// its words stay on the status line (the lasting problem), so a window that attaches later
    /// reads them there, and a failure after that is told with a window attached.
    #[test]
    fn an_engine_failure_with_no_window_is_told_and_a_window_that_attaches_later_reads_it() {
        let (mut app, _n, told) = headless();
        app.on_engine_event(fatal("PlayReady is not available on this PC"));
        assert_eq!(*told.borrow(), [("PlayReady is not available on this PC".to_owned(), false)]);
        assert_eq!(app.problem(), Some("PlayReady is not available on this PC"));

        app.window_attached(None);
        assert_eq!(app.problem(), Some("PlayReady is not available on this PC"), "the window that attaches reads it on the status line");

        app.on_engine_event(fatal("a second thing broke"));
        assert_eq!(told.borrow().last(), Some(&("a second thing broke".to_owned(), true)), "with a window attached the notice is told so");
        assert_eq!(told.borrow().len(), 2);
    }

    /// A sign-in Apple refuses opens Apple's sign-in window by itself, which is the user's notice;
    /// one the app cannot open a window for, and one that failed to open, is told.
    #[test]
    fn a_sign_in_that_opens_its_own_window_is_not_told_and_one_that_failed_is() {
        let (mut app, n, told) = headless();
        app.set_sign_in(|| {});
        app.on_engine_event(fatal(prestissimo_protocol::SIGN_IN_REFUSED));
        assert!(told.borrow().is_empty(), "the sign-in window opens: {:?}", told.borrow());
        assert!(app.problem().is_some_and(|p| p.contains("sign in")), "{:?}", app.problem());

        n.send(Update::SignInFinished(Finished::Failed("Apple's sign-in window could not open; run `prestissimo setup --paste`".into())));
        app.poll_inbox();
        assert_eq!(*told.borrow(), [("Apple's sign-in window could not open; run `prestissimo setup --paste`".to_owned(), false)]);
        assert_eq!(app.problem(), Some("Apple's sign-in window could not open; run `prestissimo setup --paste`"));

        // No way to open a window: the engine's own words are all there is, and they are told.
        let (mut app, _n, told) = headless();
        app.on_engine_event(fatal(prestissimo_protocol::SIGN_IN_REFUSED));
        assert_eq!(*told.borrow(), [(prestissimo_protocol::SIGN_IN_REFUSED.to_owned(), false)]);
    }

    /// An engine that stops under a song, and does not come back, is told: the status line says to
    /// press space, and nobody may be there to read it.
    #[test]
    fn an_engine_that_stopped_under_a_song_is_told() {
        let (mut app, _n, told) = headless();
        play_c0(&mut app);
        // The first loss is restarted by the player itself; the second is not.
        app.on_engine_event(Event::Exiting { reason: "engine process ended".into() });
        assert!(told.borrow().is_empty(), "restarted: nothing to say yet");
        app.on_engine_event(Event::Exiting { reason: "engine process ended".into() });
        let said = "The engine stopped (engine process ended): press space to resume";
        assert_eq!(*told.borrow(), [(said.to_owned(), false)]);
        assert_eq!(app.status(), Some(said), "and a window that attaches later reads it");
        app.window_attached(None);
        assert_eq!(app.status(), Some(said));
    }

    /// A plugin that stops is told with its name, and the status line has it too.
    #[test]
    fn a_plugin_that_stops_is_told() {
        let (mut app, n, told) = headless();
        n.send(Update::PluginStopped { plugin: 0, why: "Audiobooks stopped: it panicked".into() });
        app.poll_inbox();
        assert_eq!(*told.borrow(), [("Audiobooks stopped: it panicked".to_owned(), false)]);
        assert_eq!(app.status(), Some("Audiobooks stopped: it panicked"));
    }

    /// An app that has no failure notice (a test's, or a window's) is not harmed by a failure.
    #[test]
    fn an_app_with_no_notice_tells_no_one() {
        let mut app = App::new(FakeCatalog::demo(3), RecordingEngine::default(), Saved::default());
        app.on_engine_event(fatal("nothing can play"));
        assert_eq!(app.problem(), Some("nothing can play"));
    }
}
