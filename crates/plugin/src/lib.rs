//! The SDK for Prestissimo plugins.
//!
//! A plugin is a Rust `cdylib` that Prestissimo loads at start from
//! `%LOCALAPPDATA%\prestissimo\plugins\<id>\`, beside a `manifest.toml`. It implements [`Plugin`]
//! and exports itself with [`export!`]. Nothing Rust-specific crosses between the two: the
//! [`abi`] module is a C interface, and every value crosses as JSON. Prestissimo never has to be
//! rebuilt for a plugin.
//!
//! The rules:
//!
//! - Each plugin runs on its own thread. Its [`Event`]s arrive there, one at a time. Return from
//!   [`Plugin::event`] quickly: work that waits belongs on threads the plugin starts itself.
//! - A plugin reaches Prestissimo through its [`Host`], from any of its threads. Every call is
//!   answered on the calling thread. Every call but [`Host::act`] is answered at once; `act` waits
//!   for Prestissimo's player, for up to 5 seconds, so it belongs on a thread the plugin starts
//!   and not in [`Plugin::event`].
//! - A plugin with a mode publishes its screen with [`Host::show`], built from blocks (lists,
//!   pages, forms and text). Prestissimo draws it in its own look and handles the cursor,
//!   scrolling, typing and local search; the plugin hears only what matters (Enter on a row, an
//!   action key, a submitted form, a remote search, going back).
//! - A Pause, from [`Event::Transport`] or [`Event::Player`], is reflected at once.
//! - The keys its screen does not use in its mode are the player's, the same in every mode: Space,
//!   Left and Right, `n` and `p`, `[` and `]` (speed, while the player service plays for the
//!   plugin), `+`, `-` and `m` (the player's one volume and mute), `,`, `?` and `q`. The plugin
//!   hears what they did through [`Event::Player`], speed and volume included
//!   ([`PlayerEvent::Speed`], [`PlayerEvent::Volume`]). The play bar and the status line are the
//!   player's too: a plugin draws only its content area.
//! - On [`Event::Quit`], finish quickly. Prestissimo waits at most 2 seconds, then exits anyway.
//!   Note your place there: a plugin that was playing when a window took over from a headless
//!   player hears [`Event::PlayOn`] in the window, right after [`Event::Started`]. Nothing else
//!   means play on: `Started` comes at every start, in a headless player too.
//! - A panic in plugin code stops that plugin, and Prestissimo carries on. The panic's message
//!   goes to the plugin's log as one line, never to the console. A worse crash ends Prestissimo,
//!   as with any native code.
//! - A message across the boundary is at most [`MAX_MESSAGE`] bytes. A longer one is refused.
//! - The host API never hands out the Apple user token or lyrics.
//!
//! A minimal plugin:
//!
//! ```no_run
//! use prestissimo_plugin::{export, Body, Event, Host, Line, Plugin, Screen, Span, Tone};
//!
//! struct Hello {
//!     host: Host,
//! }
//!
//! impl Plugin for Hello {
//!     fn new(host: Host) -> Self {
//!         Hello { host }
//!     }
//!
//!     fn event(&mut self, event: Event) {
//!         if event == Event::ModeOpened {
//!             let line = Line { spans: vec![Span { text: "Hello from a plugin".into(), tone: Tone::Accent }] };
//!             self.host.show(Screen { header: None, body: Body::Text(vec![line]), actions: Vec::new(), back: None });
//!         }
//!     }
//! }
//!
//! export!(Hello);
//! ```
//!
//! The `testkit` feature adds a stand-in host for a plugin's own tests ([`testkit`]).

pub mod abi;
mod host;
#[cfg(feature = "testkit")]
pub mod testkit;
mod types;

pub use abi::Panicked;
pub use host::Host;
pub use types::*;

/// So a plugin uses the same `serde_json::Value` as the SDK.
pub use serde_json;

/// The plugin API version. A plugin built for another version is not loaded.
pub const API_VERSION: u32 = 1;

/// The longest message across the boundary, in bytes: 16 MiB, as on the control pipe.
pub const MAX_MESSAGE: usize = 16 << 20;

/// A plugin. See the crate documentation for the rules.
pub trait Plugin: Send + 'static {
    /// Called once, on the plugin's thread, before any event.
    fn new(host: Host) -> Self
    where
        Self: Sized;

    /// One event, on the plugin's thread.
    fn event(&mut self, event: Event);
}
