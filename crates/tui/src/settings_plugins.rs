//! Settings' Plugins section (see crate::app::settings): each plugin found in the plugins folder
//! with its version and author, on or off, and why one did not load (a dim row, with the whole
//! reason on the line under the page). A plugin that stopped after an error says so until the
//! next start. In a player that does not run plugins (another Prestissimo has remote control),
//! each says it does not run here. Turning one on or off is saved at once in the state file
//! ([`App::set_plugins_state`]) and takes effect at the next start, since plugins load once, as
//! Prestissimo starts; the section says so. Each change is made to the list as the file holds it
//! then, so two windows never undo each other's changes. Then the plugins folder, which Enter
//! opens.
//!
//! The section shows once the player has told Settings what it found ([`App::set_plugin_status`]),
//! before About and help. A child module of settings (declared there), so it works on Settings'
//! state and the app's.

use super::{Item, Row, Section, Tone, ROWS};
use crate::app::App;
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::plugins_dll::{plugin_key, LoadState};
use crate::state::{load_plugins_off, save_plugins_off};
use prestissimo_pluginhost::Found;
use std::path::PathBuf;

/// A plugin found in the plugins folder, as Settings lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginEntry {
    /// Its folder's name, which is its id for every plugin that loads: the name the list of
    /// plugins turned off holds.
    pub key: String,
    /// Its name, or its folder's when its manifest could not be read.
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    /// What became of it as the player started.
    pub state: LoadState,
    /// Why it stopped since, on its own (after an error in its code).
    pub stopped: Option<String>,
}

/// What Settings knows of plugins.
#[derive(Default)]
pub struct PluginsInfo {
    pub entries: Vec<PluginEntry>,
    /// The plugins turned off, by key, as last read or saved.
    pub off: Vec<String>,
    /// The state file that holds the list of plugins turned off.
    state: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    /// Whether the section shows: the player told Settings about plugins.
    shown: bool,
}

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// What the player found in the plugins folder as it started: each folder, with what became
    /// of it. The Plugins section shows from now on.
    pub fn set_plugin_status(&mut self, found: Vec<(Found, LoadState)>) {
        self.settings.plugins.entries = found
            .into_iter()
            .map(|(found, state)| {
                let key = plugin_key(&found);
                match &found.manifest {
                    Ok(m) => PluginEntry { key, name: m.name.clone(), version: m.version.clone(), author: m.author.clone(), description: m.description.clone(), state, stopped: None },
                    Err(_) => PluginEntry { name: key.clone(), key, version: String::new(), author: String::new(), description: String::new(), state, stopped: None },
                }
            })
            .collect();
        self.settings.plugins.shown = true;
        self.rebuild_settings_rows();
    }

    /// The plugins folder, for its row in the Plugins section, which shows from now on.
    pub fn set_plugins_folder(&mut self, folder: PathBuf) {
        self.settings.plugins.folder = Some(folder);
        self.settings.plugins.shown = true;
        self.rebuild_settings_rows();
    }

    /// The state file that holds the plugins turned off. The list is read from it now, and again
    /// each time one is turned on or off, just before the change is saved there.
    pub fn set_plugins_state(&mut self, state: PathBuf) {
        self.settings.plugins.off = load_plugins_off(&state);
        self.settings.plugins.state = Some(state);
        self.dirty = true;
    }

    /// The page's rows: [`ROWS`], with the Plugins section before About and help once it shows.
    /// The cursor stays on its item.
    fn rebuild_settings_rows(&mut self) {
        let s = &mut self.settings;
        let old = s.rows.get(s.cursor.selected).copied();
        let mut rows = ROWS.to_vec();
        if s.plugins.shown {
            let at = rows.iter().position(|r| *r == Row::Header(Section::About)).unwrap_or(rows.len());
            let mut section = vec![Row::Header(Section::Plugins)];
            section.extend((0..s.plugins.entries.len()).map(|i| Row::Item(Item::Plugin(i))));
            section.extend([Row::Item(Item::PluginsFolder), Row::Item(Item::PluginsNote), Row::Gap]);
            rows.splice(at..at, section);
        }
        s.rows = rows;
        let kept = old.and_then(|r| s.rows.iter().position(|x| *x == r)).filter(|&i| s.selectable_at(i));
        s.cursor.selected = kept.unwrap_or_else(|| s.first_selectable());
        self.dirty = true;
    }

    fn plugin_entry(&self, i: usize) -> Option<&PluginEntry> {
        self.settings.plugins.entries.get(i)
    }

    /// Plugin number `plugin` of the player stopped on its own: its row says so until the next
    /// start.
    pub(crate) fn settings_plugin_stopped(&mut self, plugin: usize, why: &str) {
        let Some(id) = self.plugins.get(plugin).map(|p| p.id().to_owned()) else { return };
        let entries = &mut self.settings.plugins.entries;
        // Only a plugin loaded from its folder: a compiled-in one may have the same id.
        if let Some(e) = entries.iter_mut().find(|e| e.state == LoadState::Loaded && e.key.eq_ignore_ascii_case(&id)) {
            e.stopped = Some(why.to_owned());
            self.dirty = true;
        }
    }

    fn plugin_off(&self, key: &str) -> bool {
        self.settings.plugins.off.iter().any(|o| o.eq_ignore_ascii_case(key))
    }

    pub(super) fn plugin_label(&self, i: usize) -> &str {
        self.plugin_entry(i).map_or("Plugin", |e| e.name.as_str())
    }

    /// Whether plugin `i` tried to load and could not.
    pub(super) fn plugin_failed(&self, i: usize) -> bool {
        self.plugin_entry(i).is_some_and(|e| matches!(e.state, LoadState::Failed(_)))
    }

    /// Where plugin `i` stands: on or off now and from the next start, with its version and
    /// author; or why it did not load.
    pub(super) fn plugin_value(&self, i: usize) -> (String, Tone) {
        let Some(e) = self.plugin_entry(i) else { return (String::new(), Tone::Muted) };
        let with_details = |state: &str| {
            let mut text = state.to_string();
            for detail in [&e.version, &e.author].into_iter().filter(|d| !d.is_empty()) {
                text.push_str(" · ");
                text.push_str(detail);
            }
            text
        };
        match (self.plugin_off(&e.key), &e.state) {
            (false, LoadState::Failed(why)) => (format!("Could not load: {why}"), Tone::Muted),
            (true, LoadState::Loaded) => ("Off at the next start".into(), Tone::Warn),
            (true, _) => (with_details("Off"), Tone::Off),
            (false, LoadState::Loaded) if e.stopped.is_some() => (with_details("Stopped"), Tone::Warn),
            (false, LoadState::Loaded) => (with_details("On"), Tone::On),
            (false, LoadState::Off) => ("On at the next start".into(), Tone::On),
            (false, LoadState::NotHere) => (with_details("Not running here"), Tone::Muted),
        }
    }

    /// The line under the page for plugin `i`: why it did not load, why it stopped, why it does
    /// not run here, or what it is.
    pub(super) fn plugin_about(&self, i: usize) -> String {
        let Some(e) = self.plugin_entry(i) else { return String::new() };
        let off = self.plugin_off(&e.key);
        match (&e.state, &e.stopped) {
            (LoadState::Failed(why), _) if !off => format!("{why} Enter turns it off."),
            (LoadState::Loaded, Some(why)) if !off => format!("{why} It starts again the next time Prestissimo starts. Enter turns it off."),
            (LoadState::NotHere, _) => {
                "Plugins run in the Prestissimo that has remote control, and another one has it. Enter turns this one on or off from the next start".into()
            }
            _ if e.description.trim().is_empty() => Item::Plugin(i).about().into(),
            _ => format!("{}. Enter turns it on or off from the next start", e.description.trim().trim_end_matches('.')),
        }
    }

    /// Enter, Space, Left or Right on plugin `i`: off if it shows on, on if it shows off, from
    /// the next start. The change is made to the list as the state file holds it now (another
    /// window may have changed it since), saved at once, and the page shows the list saved.
    pub(super) fn toggle_plugin(&mut self, i: usize) {
        let Some(e) = self.plugin_entry(i) else { return };
        let (key, name) = (e.key.clone(), e.name.clone());
        let off = !self.plugin_off(&key);
        let plugins = &mut self.settings.plugins;
        let mut list = match &plugins.state {
            Some(path) => load_plugins_off(path),
            None => plugins.off.clone(),
        };
        list.retain(|o| !o.eq_ignore_ascii_case(&key));
        if off {
            list.push(key);
        }
        self.status = Some(match plugins.state.as_ref().map_or(Ok(()), |path| save_plugins_off(path, &list)) {
            Ok(()) => {
                plugins.off = list;
                format!("{name} {} at the next start", if off { "turns off" } else { "turns on" })
            }
            Err(e) => format!("{name} could not be turned {}: {e:#}", if off { "off" } else { "on" }),
        });
        self.dirty = true;
    }

    /// Enter on the plugins folder: Explorer opens it, made first if it is not there yet.
    pub(super) fn open_plugins_folder(&mut self) {
        let Some(folder) = self.settings.plugins.folder.clone() else {
            self.status = Some("The plugins folder is not known: %LOCALAPPDATA% is not set to a full path".into());
            return;
        };
        if let Err(e) = std::fs::create_dir_all(&folder) {
            self.status = Some(format!("The plugins folder could not be made: {e}"));
            return;
        }
        self.open_target(&folder.display().to_string(), "The plugins folder is open");
    }
}
