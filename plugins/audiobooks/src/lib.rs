//! Audiobooks from an Audiobookshelf server, in step with Prologue: a plugin for Prestissimo.

pub mod abs;
pub mod carry_over;
// The place rules are the worker's, which comes with the plugin's screens and playback.
#[allow(dead_code)]
mod places;
#[allow(dead_code)]
mod settings;

/// The plugin's id, as its manifest gives it.
pub const ID: &str = "audiobooks";
