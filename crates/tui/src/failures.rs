//! Telling the user of a failure that nobody may be looking at.
//!
//! The player runs in the background, so an error can come with no window open: the engine
//! failing, a sign-in Apple refuses, a plugin that stops. Each reaches the status line, where a
//! window that attaches later reads it: the engine's lasting words stay there until the user acts
//! (see [`App::problem`]), and any other failure told while no window is attached is kept for the
//! window that attaches next, which shows it on its status line, once, even when other notes came
//! in between ([`App::tell_failure_kept`]). Each also goes to the failure notice the player set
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

    /// A failure that stops the engine or a sign-in from working, said out loud: `text` goes to the
    /// failure notice with whether a window is attached. The words are kept as the player's lasting
    /// problem ([`App::problem`]), where a window that attaches later reads them.
    pub(super) fn tell_failure(&mut self, text: &str) {
        let window = self.window;
        if let Some(notice) = self.failure_notice.as_mut() {
            notice(text, window);
        }
    }

    /// A failure that has no lasting place, said out loud as [`App::tell_failure`] does, with `said`
    /// for the notice, and with no window attached also kept as `shown`: the status line of the
    /// window that attaches next, whatever other notes (a library sync's, a plugin's) came in
    /// before it. The words may differ: a balloon has no key to press, the status line has.
    pub(super) fn tell_failure_kept(&mut self, said: &str, shown: &str) {
        if !self.window {
            self.unseen_failure = Some(shown.to_owned());
        }
        self.tell_failure(said);
    }

    /// The engine stopped under a song and did not come back: said out loud and kept for the next
    /// window, and the words for the status line, which say to press space (a balloon says to open
    /// Prestissimo, as it has no key to press).
    pub(super) fn tell_engine_stopped(&mut self, reason: &str) -> String {
        let shown = format!("The engine stopped ({reason}): press space to resume");
        let said = format!("The engine stopped ({reason}). Open Prestissimo to play again.");
        self.tell_failure_kept(&said, &shown);
        shown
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
        let said = "The engine stopped (engine process ended). Open Prestissimo to play again.";
        let shown = "The engine stopped (engine process ended): press space to resume";
        assert_eq!(*told.borrow(), [(said.to_owned(), false)], "a balloon has no space key to press: it says to open Prestissimo");
        assert!(!said.contains("press space"));
        assert_eq!(app.status(), Some(shown), "and a window that attaches later reads it");
        app.window_attached(None);
        assert_eq!(app.status(), Some(shown));
    }

    /// The last failure told while no window was attached is on the status line of the window that
    /// attaches next, though other notes (a library sync's, say) came in after it; it is shown once.
    #[test]
    fn a_failure_told_with_no_window_is_what_the_next_window_shows_whatever_came_between() {
        let (mut app, n, told) = headless();
        play_c0(&mut app);
        app.on_engine_event(Event::Exiting { reason: "engine process ended".into() });
        app.on_engine_event(Event::Exiting { reason: "engine process ended".into() });
        assert_eq!(told.borrow().len(), 1);
        // Notes that come in after it overwrite the status line, as passing notes do.
        app.set_status("Library synced: 3 songs");
        n.send(Update::PluginStopped { plugin: 0, why: "Audiobooks stopped: it panicked".into() });
        app.poll_inbox();
        assert_eq!(app.status(), Some("Audiobooks stopped: it panicked"));
        app.set_status("Another note");
        assert_eq!(app.status(), Some("Another note"));

        // The window that comes finds the last failure told, not the last note.
        app.window_attached(None);
        assert_eq!(app.status(), Some("Audiobooks stopped: it panicked"));
        // Shown once: the next window finds the status line as it is.
        app.window_gone();
        app.set_status("A note while the window was gone");
        app.window_attached(None);
        assert_eq!(app.status(), Some("A note while the window was gone"));
    }

    /// A failure told with a window attached is on its status line already, and nothing is kept for
    /// the next window.
    #[test]
    fn a_failure_told_with_a_window_attached_is_not_kept_for_the_next() {
        let (mut app, n, told) = headless();
        app.window_attached(None);
        n.send(Update::PluginStopped { plugin: 0, why: "Audiobooks stopped: it panicked".into() });
        app.poll_inbox();
        assert_eq!(*told.borrow(), [("Audiobooks stopped: it panicked".to_owned(), true)]);
        app.window_gone();
        app.set_status("A note while the window was gone");
        app.window_attached(None);
        assert_eq!(app.status(), Some("A note while the window was gone"), "nothing kept: the first window had it");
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
