//! The in-process mode interface: what the player offers a plugin in its own process, and what it
//! asks of one. The player sees each DLL plugin through it ([`crate::plugins_dll`]), and the
//! tests add stand-ins of their own. Nothing outside this crate implements it.
//!
//! The player is the harness, and Apple Music is its own, built-in source. The player has modes:
//! Apple Music's, the default, and one for each plugin. A plugin's mode is its own content area,
//! between the player's top row (its brand, and the mode label naming the modes) and the play bar;
//! nothing of Apple Music shows there, and nothing of the plugin shows in Apple Music's mode. `0`
//! moves to the next mode, and `prestissimo <id>` starts in a plugin's. In its mode a plugin sees
//! every key first.
//!
//! Everything every mode shares is the player's, built once and showing what is heard (see
//! [`crate::app::source`]): the play bar (state, title, speed, volume, progress), the status line
//! (the plugin's notices and its key hints go through it; its question is the one box of
//! [`crate::app::question`], with only its keys on the status line), the transport keys
//! (Space, `n`, `p`, Left, Right, `[` and `]`), the one volume with `+`, `-` and `m`, the audio
//! output, Settings (`,`), the keys list (`?`) and quitting (`q`, and Ctrl+C asked twice). A plugin
//! draws only its content area, and its [`Plugin::now_playing`], [`Plugin::speed`] and
//! [`Plugin::command`] are how the player's bar and keys reach what it plays.
//!
//! Switching modes never changes what is heard: a book plays on while the user looks through
//! Apple Music. One source plays at a time:
//!
//! - The moment a plugin starts playing ([`Plugin::now_playing`] says playing or loading), the
//!   player pauses Apple Music, and a station or Autoplay waiting to start stays quiet. Nothing of
//!   Apple Music starts by itself while the plugin plays.
//! - The moment anything of Apple Music is about to play, the player sends the plugin playing
//!   [`Command::Pause`]: it pauses and keeps its place, ready to play on in its own mode.
//! - The media keys, the Windows media overlay and AI clients' transport reach the source that
//!   last started playing, whichever mode is on screen ([`Plugin::command`]); in Apple Music's
//!   mode the screen's own keys stay Apple Music's.
//!
//! Every method runs on the player's UI thread and must not block. Work that waits (devices, the
//! network) belongs on the plugin's own threads, which hand their results back through the
//! [`Mailbox`]; the player wakes and passes each one to [`Plugin::message`].

pub use prestissimo_protocol::control::{NowPlaying, SongInfo};

use crossterm::event::KeyEvent;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::any::Any;
use std::sync::Arc;
use std::time::Instant;

/// The smallest area [`Plugin::draw`] is given; a smaller window shows the player's own
/// "enlarge the window" line instead.
pub const MIN_AREA: (u16, u16) = (24, 3);

/// A plugin, as the player sees it. See the crate documentation for the rules.
pub trait Plugin: Send {
    /// Its name, in the mode label ("Audiobooks").
    fn title(&self) -> &str;

    /// Its launch word: `prestissimo <id>` starts on its screen. Lowercase, no spaces.
    fn id(&self) -> &str;

    /// Given once, before anything else: how the plugin's threads reach it.
    fn attach(&mut self, mailbox: Mailbox);

    /// Whether it has a mode: a screen of its own in the mode label and on `0`. One without a
    /// mode still runs (it may watch what plays, or play itself); its notices go to Apple Music's
    /// status line.
    fn has_mode(&self) -> bool {
        true
    }

    /// Its mode comes on screen. Start what the screen needs; nothing before this may touch a
    /// device.
    fn open(&mut self);

    /// Another mode comes on screen. What it plays plays on.
    fn close(&mut self);

    /// Whether it has something to play: playing, or paused and ready to play on, in its mode or
    /// not.
    fn holds_audio(&self) -> bool;

    /// A key, while its mode is on screen. [`Reply::Ignored`] leaves the key to the player: the
    /// transport keys, `+`, `-`, `m`, `,` and `?` act, `q` quits, `0` (or `Alt+0`) moves to the
    /// next mode, and anything else is dropped. AltGr arrives as Ctrl and Alt together with the
    /// character it typed (`@` on a German layout, say): treat it as that plain character, not a
    /// shortcut.
    fn key(&mut self, key: KeyEvent) -> Reply;

    /// Whether a key of its screen is its own (an action on it), so the player leaves it out of
    /// the key hints it adds for the transport.
    fn uses_key(&self, key: char) -> bool {
        let _ = key;
        false
    }

    /// Its own key hints for the status line, each with the rank and place Apple Music's own have, fitted with the player's by the one function both modes use.
    fn hints(&self) -> Vec<crate::app::source::Hint> {
        Vec::new()
    }

    /// The yes or no question it asks, which shows in the one question box ([`crate::app::question`]),
    /// with only its keys on the status line: `y` answers yes, any other key no.
    fn question(&self) -> Option<&str> {
        None
    }

    /// Whether its body takes Left and Right to move along a shelf of cards, so the status line
    /// says "move" for them (as Apple Music's shelves do) and not "seek".
    fn arrows_move(&self) -> bool {
        false
    }

    /// Whether a key types text now (a form, a search box): the player's own keys, Space
    /// included, are text then, and it adds no key hints.
    fn typing(&self) -> bool {
        false
    }

    /// Whether what it plays has chapters, so `n` and `p` move between them.
    fn has_chapters(&self) -> bool {
        false
    }

    /// Whether what it plays can change speed ([`Command::Speed`]), so `[` and `]` do.
    fn has_speed(&self) -> bool {
        false
    }

    /// Something its threads sent through its [`Mailbox`]. It may arrive after the screen closed.
    fn message(&mut self, message: Box<dyn Any + Send>);

    /// Draws its whole screen into `area` (at least [`MIN_AREA`]): the window under the player's
    /// top row. Nothing of Apple Music is shown meanwhile.
    fn draw(&self, buf: &mut Buffer, area: Rect, now: Instant);

    /// What it plays, while it holds the speakers, for AI clients and the Windows media overlay.
    /// Its state ("playing", "loading" or "paused") is how the player knows it plays.
    fn now_playing(&self, now: Instant) -> Option<NowPlaying>;

    /// How fast what it plays moves while it plays: 1.0 is normal speed, 2.0 twice as fast (an
    /// audiobook at 2x). Plugins that watch what plays hear it, so playing on at speed is not
    /// taken for a seek.
    fn speed(&self) -> f64 {
        1.0
    }

    /// A transport command while it holds the speakers, from a media key or an AI client, or a
    /// Pause from the player because Apple Music is about to play. After a Pause returns,
    /// [`Plugin::now_playing`] says paused. An error is one short sentence for the user.
    fn command(&mut self, command: Command) -> Result<(), String>;

    /// Whether its screen changes by itself (a clock running): the player then redraws four
    /// times a second. Idle, it must be false, so the player sleeps.
    fn wants_tick(&self) -> bool {
        false
    }

    /// The title of the mode `0` moves to from its mode ("Apple Music" after the last plugin),
    /// for its key hints. Given each time just before [`Plugin::open`].
    fn next_mode(&mut self, title: &str) {
        let _ = title;
    }

    /// Prestissimo is quitting: start finishing now. Every plugin hears this before the first
    /// one is dropped, so their drops wait for their work side by side, not one after another.
    fn quitting(&mut self) {}
}

/// What a plugin did with a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Handled,
    /// The player's own keys apply (see [`Plugin::key`]).
    Ignored,
}

/// A transport command for a plugin that holds the speakers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    PlayPause,
    Next,
    Previous,
    /// Back by the plugin's own skip interval (Left in the player).
    Back,
    /// Forward by the plugin's own skip interval (Right in the player).
    Forward,
    /// To this many seconds into what plays.
    Seek(f64),
    /// To this speed (1.0 is normal), from `[` and `]`; the plugin or its player clamps it.
    Speed(f64),
}

/// A plugin's way back to the player from its own threads. Each [`Mailbox::send`] wakes the
/// player, which hands the message to [`Plugin::message`]. Sending after the player has exited
/// does nothing.
#[derive(Clone)]
pub struct Mailbox(Arc<dyn Fn(Box<dyn Any + Send>) + Send + Sync>);

impl Mailbox {
    pub fn new(deliver: impl Fn(Box<dyn Any + Send>) + Send + Sync + 'static) -> Self {
        Mailbox(Arc::new(deliver))
    }

    pub fn send<T: Any + Send>(&self, message: T) {
        (self.0)(Box::new(message));
    }
}

impl std::fmt::Debug for Mailbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Mailbox")
    }
}

/// Opens a link, a file or a Windows Settings page (`ms-settings:bluetooth`) the way Explorer
/// would.
pub fn open_target(target: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                window: *mut c_void,
                operation: *const u16,
                file: *const u16,
                parameters: *const u16,
                directory: *const u16,
                show: i32,
            ) -> *mut c_void;
        }
        let operation: Vec<u16> = "open\0".encode_utf16().collect();
        let file: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
        // SAFETY: NUL-terminated strings that outlive the call; 1 is SW_SHOWNORMAL.
        let r = unsafe { ShellExecuteW(std::ptr::null_mut(), operation.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
        if (r as isize) <= 32 {
            return Err(format!("Windows answered {}", r as isize));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open").arg(target).spawn().map(drop).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_mailbox_delivers_any_message_and_clones_share_the_way_back() {
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let mailbox = Mailbox::new(move |m| tx.lock().unwrap().send(m).unwrap());
        let copy = mailbox.clone();
        std::thread::spawn(move || copy.send(7u32)).join().unwrap();
        mailbox.send("words");
        assert_eq!(*rx.recv().unwrap().downcast::<u32>().unwrap(), 7);
        assert_eq!(*rx.recv().unwrap().downcast::<&str>().unwrap(), "words");
    }
}
