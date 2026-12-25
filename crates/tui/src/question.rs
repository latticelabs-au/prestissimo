//! The one yes or no question, for every mode: Apple Music's own (sign out, unlink claude.ai,
//! remove a plugin, delete from the library) and every plugin's ([`crate::inproc::Plugin::question`],
//! from its mode or from its Settings page). It is one box over the content area, drawn by `ui`
//! through the one panel ([`crate::look::panel`]); the status line shows only its keys while it is
//! open. One key function ([`App::question_key`]) answers every question, ahead of every other
//! key: `y` is yes, Esc, Backspace and `n` are no. A question of Apple Music's (sign out, unlink,
//! remove, delete) is strict: any other key does nothing, so a held key can never answer a
//! destructive question by accident. A plugin's is not (the plugin contract): any other key is no,
//! except a held key (a repeat), and Ctrl or Alt keys, which do nothing (Alt+0 is the player's, and
//! Ctrl+C is handled before any question). While Settings or the keys list covers a plugin's
//! question, the list takes the keys and the question waits.
//!
//! A child module of crate::app, like plugins.rs, so it reads the app's own state.

use super::settings::Confirm;
use super::{actions, App};
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// What a plugin's question answers with: yes on `y`, no on anything else.
pub const PLUGIN_KEYS: &str = "y yes  any other key no";

/// What a key does to an open question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Yes,
    No,
    /// Taken, and nothing happens.
    Ignore,
    /// Not the question's: the player's own key.
    Pass,
}

/// The one rule for a key meeting a question. `strict`: only `y`, Esc, Backspace and `n` answer.
pub fn verdict(strict: bool, key: &KeyEvent) -> Verdict {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    if strict {
        return match key.code {
            KeyCode::Char('y' | 'Y') if !ctrl && !alt => Verdict::Yes,
            KeyCode::Esc | KeyCode::Backspace | KeyCode::Char('n' | 'N') => Verdict::No,
            _ => Verdict::Ignore,
        };
    }
    if ctrl != alt {
        // Only Alt+0 (the next mode) is the player's. Settings and the keys list would open
        // under the box and leave the question hidden, so those keys wait for the answer.
        return if alt && key.code == KeyCode::Char('0') { Verdict::Pass } else { Verdict::Ignore };
    }
    match key.code {
        // A key held down from before the question came answers nothing.
        _ if key.kind == KeyEventKind::Repeat => Verdict::Ignore,
        KeyCode::Char('y' | 'Y') => Verdict::Yes,
        _ => Verdict::No,
    }
}

/// Whose question is open, in the order the box shows them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    Settings,
    Delete,
    /// The plugin whose mode is on screen.
    Plugin(usize),
    /// A plugin's page in Settings, or the marketplace.
    Page,
}

/// The open question, ready to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// The box's title: the plugin's for a plugin's question.
    pub title: String,
    /// The question, in bold.
    pub question: String,
    /// More words under it; may be empty.
    pub note: String,
    /// The keys that answer it, in the one hint style (also the status line's words).
    pub keys: String,
}

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// The open question, if one is: a Settings question, the delete question of the actions
    /// menu, or a plugin's. O(1) checks; the text is built only while one is open.
    pub fn ask(&self) -> Option<Ask> {
        match self.open_question()? {
            Open::Settings => {
                let question = self.settings.confirm.as_ref()?;
                let removing = match question {
                    Confirm::RemovePlugin { name, .. } => format!("Remove {name}?"),
                    Confirm::ReplacePlugin { name, how, .. } => format!("Replace {name}, {how}, with the listed one?"),
                    _ => String::new(),
                };
                let (title, ask, note, keys) = match question {
                    Confirm::SignOut => (
                        "Sign out",
                        "Sign out of Apple Music?".to_string(),
                        "The saved sign-in and the sign-in window's data are deleted and playback stops. Apple's sign-in window comes back when you next play.",
                        "y sign out  esc keep it",
                    ),
                    Confirm::Unlink(_) => (
                        "Unlink claude.ai",
                        "Unlink claude.ai from this PC?".to_string(),
                        "Every AI client connected through your relay is signed out. The relay stays in your Cloudflare account.",
                        "y unlink  esc keep it",
                    ),
                    Confirm::RemovePlugin { .. } => (
                        "Remove a plugin",
                        removing,
                        "Its files go from the plugins folder; its settings stay. A plugin running now goes once Prestissimo restarts (quit it with q or from its icon, then open it again).",
                        "y remove  esc keep it",
                    ),
                    Confirm::ReplacePlugin { .. } => (
                        "Replace a plugin",
                        removing,
                        "Its settings stay. A plugin running now is replaced once Prestissimo restarts (quit it with q or from its icon, then open it again).",
                        "y replace  esc keep it",
                    ),
                };
                Some(Ask { title: title.into(), question: ask, note: note.into(), keys: keys.into() })
            }
            Open::Delete => {
                let actions::Mode::Confirm(t) = self.actions_mode() else { return None };
                Some(Ask {
                    title: "Delete from Library".into(),
                    question: format!("Delete \"{}\" from your library?", actions::item_name(&t.item)),
                    note: "It goes from your library on all your devices.".into(),
                    keys: "y delete  esc keep it".into(),
                })
            }
            Open::Plugin(_) => {
                let plugin = self.open_plugin_screen()?;
                Some(Ask { title: plugin.title().to_owned(), question: plugin.question()?.to_owned(), note: String::new(), keys: PLUGIN_KEYS.into() })
            }
            Open::Page => {
                let view = self.plugin_page_view()?;
                let question = view.question()?;
                let title = self.plugin_page_title().and_then(|t| t.rsplit(" › ").next().map(str::to_owned)).unwrap_or_else(|| "Question".into());
                Some(Ask { title, question: question.to_owned(), note: String::new(), keys: PLUGIN_KEYS.into() })
            }
        }
    }
}

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// Whose question is open, in the one order and with the one wait-under-Settings rule that
    /// both [`App::ask`] (what is drawn) and [`App::question_key`] (who takes the keys) follow. O(1).
    fn open_question(&self) -> Option<Open> {
        if self.settings.confirm.is_some() {
            return Some(Open::Settings);
        }
        if matches!(self.actions_mode(), actions::Mode::Confirm(_)) {
            return Some(Open::Delete);
        }
        if let Some(plugin) = self.open_plugin_screen().filter(|_| !self.settings_shown()) {
            if plugin.question().is_some() {
                return self.plugin.map(Open::Plugin);
            }
        }
        self.plugin_page_view().and_then(|view| view.question()).map(|_| Open::Page)
    }

    /// A key while a question is open, ahead of every other key. True when it was taken. The
    /// answer goes to whoever asked: Settings, the actions menu, or the plugin (which hears `y`
    /// for yes and Esc for no, whatever key was pressed).
    pub(crate) fn question_key(&mut self, key: KeyEvent) -> bool {
        let Some(open) = self.open_question() else { return false };
        let yes = match verdict(matches!(open, Open::Settings | Open::Delete), &key) {
            Verdict::Pass => return false,
            Verdict::Ignore => return true,
            Verdict::Yes => true,
            Verdict::No => false,
        };
        self.dirty = true;
        match open {
            Open::Settings => self.answer_settings_question(yes),
            Open::Delete => self.answer_delete_question(yes),
            Open::Plugin(i) => {
                let reply = KeyEvent::new(if yes { KeyCode::Char('y') } else { KeyCode::Esc }, KeyModifiers::NONE);
                self.plugins[i].key(reply);
                self.after_plugin(Some(i));
            }
            Open::Page => {
                let reply = KeyEvent::new(if yes { KeyCode::Char('y') } else { KeyCode::Esc }, KeyModifiers::NONE);
                self.plugin_page_key(reply);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// One rule for every question: y yes, Esc and Backspace no; a plugin's question also takes
    /// any other key as no, an Apple Music one ignores it.
    #[test]
    fn y_is_yes_and_esc_is_no_for_every_question() {
        for strict in [true, false] {
            assert_eq!(verdict(strict, &press(KeyCode::Char('y'))), Verdict::Yes);
            assert_eq!(verdict(strict, &press(KeyCode::Char('Y'))), Verdict::Yes);
            assert_eq!(verdict(strict, &press(KeyCode::Esc)), Verdict::No);
            assert_eq!(verdict(strict, &press(KeyCode::Backspace)), Verdict::No);
            assert_eq!(verdict(strict, &press(KeyCode::Char('n'))), Verdict::No);
        }
        assert_eq!(verdict(true, &press(KeyCode::Char('k'))), Verdict::Ignore, "a stray key never answers a destructive question");
        assert_eq!(verdict(true, &press(KeyCode::Enter)), Verdict::Ignore);
        assert_eq!(verdict(false, &press(KeyCode::Char('k'))), Verdict::No, "the plugin contract: any other key is no");
    }

    #[test]
    fn a_held_key_and_modified_keys_answer_no_question_wrongly() {
        let mut held = press(KeyCode::Char('y'));
        held.kind = KeyEventKind::Repeat;
        assert_eq!(verdict(false, &held), Verdict::Ignore);
        let alt = KeyEvent::new(KeyCode::Char(','), KeyModifiers::ALT);
        assert_eq!(verdict(false, &alt), Verdict::Ignore, "Alt+, would hide the question under Settings");
        let alt0 = KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT);
        assert_eq!(verdict(false, &alt0), Verdict::Pass, "Alt+0 is still the player's");
        let ctrl_y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert_eq!(verdict(true, &ctrl_y), Verdict::Ignore, "Ctrl+Y is not y");
    }
}
