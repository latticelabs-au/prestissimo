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
//! A plugin running here may give a settings page (a form block, see prestissimo_plugin's
//! `Host::settings_form`). Enter on it then opens Settings › Plugins › <its name>, where the form
//! is typed into as in a plugin's mode, and every key goes to it but Settings' own Ctrl or Alt
//! character keys (Alt+, Alt+? Alt+digits, see [`goes_to_settings`]). Enter
//! there sends the values to the plugin as its settings, on its own thread, and Esc goes back to
//! the section. Space, Left and Right still turn such a plugin on or off.
//!
//! Then "Browse plugins", which opens the marketplace (see [`super::market`]). On a plugin's row
//! `u` updates it when the plugin list holds a newer version (its row says so), and `x` removes
//! it, asked first. A plugin installed, updated or removed here takes effect at the next start,
//! and its row says so.
//!
//! The section shows once the player has told Settings what it found ([`App::set_plugin_status`]),
//! before About and help. A child module of settings (declared there), so it works on Settings'
//! state and the app's.

use super::market::MarketPage;
use super::{Item, Row, Section, Tone, ROWS};
use crate::app::blocks::{BlockView, KeyOutcome};
use crate::app::App;
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::plugins_dll::{plugin_key, LoadState};
use crate::state::{load_plugins_off, save_plugins_off};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use prestissimo_plugin::{Body, Event, Form, Screen};
use prestissimo_pluginhost::market::{Fetched, Home, Source};
use prestissimo_pluginhost::Found;
use std::collections::{HashMap, VecDeque};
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
    /// Removed in Settings while it ran: it goes at the next start.
    pub removed: bool,
    /// Where Prestissimo installed it from (None: by hand).
    pub source: Option<Source>,
    /// The repository its updates come from: the one it was installed from (with GitHub's id for
    /// it, from the plugin list), or, installed by hand, the one its manifest names.
    pub home: Home,
}

/// A folder the player found, as Settings lists it, with what became of it.
pub(super) fn entry_of(found: &Found, state: LoadState) -> PluginEntry {
    let key = plugin_key(found);
    let source = found.source.clone();
    match &found.manifest {
        Ok(m) => {
            let home = Home::of(m, source.as_ref());
            PluginEntry { key, name: m.name.clone(), version: m.version.clone(), author: m.author.clone(), description: m.description.clone(), state, stopped: None, removed: false, source, home }
        }
        Err(_) => {
            let home = source.as_ref().map_or_else(Home::default, Source::home);
            PluginEntry { name: key.clone(), key, version: String::new(), author: String::new(), description: String::new(), state, stopped: None, removed: false, source, home }
        }
    }
}

/// A plugin's page under Settings › Plugins, while it is open.
pub struct PluginPage {
    /// The player's number for the plugin.
    pub plugin: usize,
    /// Its key in the section (its row moves when the plugins folder is listed anew).
    pub key: String,
    /// Its form, as typed into.
    pub view: BlockView,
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
    pub(super) shown: bool,
    /// Each running plugin's settings page, as it last gave it, by the player's number for it.
    forms: HashMap<usize, Form>,
    /// The plugin page open, if one is.
    pub page: Option<PluginPage>,
    /// The marketplace, while it is open.
    pub market: Option<MarketPage>,
    /// The plugin list as the worker last gave it, for the update marks.
    pub(super) index: Option<Fetched>,
    /// The list kept on this PC was asked for (once, as Settings first opened).
    pub(super) index_asked: bool,
    /// The plugin list asked for and not answered yet, oldest first: whether each was "Browse
    /// plugins" (`fetch`). The worker answers in order.
    pub(super) asked: VecDeque<bool>,
    /// The plugins being installed, updated or removed on the worker, by id.
    pub(super) working: Vec<String>,
}

/// A plugin's settings page as the player draws it: its form, under a line with its version and
/// author, and Esc back to the section.
fn page_screen(entry: &PluginEntry, form: Form) -> Screen {
    let about: Vec<&str> = [entry.version.as_str(), entry.author.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
    let header = (!about.is_empty()).then(|| about.join(" · "));
    Screen { header, body: Body::Form(form), actions: Vec::new(), back: Some("Plugins".into()), ..Screen::default() }
}

/// Whether a key on a page over Settings (a plugin's settings page, or the marketplace) goes on
/// to Settings: only its Ctrl or Alt character keys (Alt+, Alt+? Alt+digits). Every other key
/// stays with the page, also one the page has no use for. Settings' cursor is still on the row
/// under the page, so Left or Right there would turn a plugin on or off, Enter would open the
/// page again, and Backspace would close Settings with whatever was typed. Ctrl and Alt together
/// is AltGr on Windows: a plain key.
pub(crate) fn goes_to_settings(key: &KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    ctrl != alt && matches!(key.code, KeyCode::Char(_))
}

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// What the player found in the plugins folder as it started: each folder, with what became
    /// of it. The Plugins section shows from now on.
    pub fn set_plugin_status(&mut self, found: Vec<(Found, LoadState)>) {
        self.settings.plugins.entries = found.into_iter().map(|(found, state)| entry_of(&found, state)).collect();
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
    pub(super) fn rebuild_settings_rows(&mut self) {
        let s = &mut self.settings;
        let old = s.rows.get(s.cursor.selected).copied();
        let mut rows = ROWS.to_vec();
        if s.plugins.shown {
            let at = rows.iter().position(|r| *r == Row::Header(Section::About)).unwrap_or(rows.len());
            let mut section = vec![Row::Header(Section::Plugins)];
            section.extend((0..s.plugins.entries.len()).map(|i| Row::Item(Item::Plugin(i))));
            section.extend([Row::Item(Item::BrowsePlugins), Row::Item(Item::PluginsFolder), Row::Item(Item::PluginsNote), Row::Gap]);
            rows.splice(at..at, section);
        }
        // The outputs found, after "System default".
        if let Some(at) = rows.iter().position(|r| *r == Row::Item(Item::Output(0))) {
            let found = self.output.len() - 1;
            rows.splice(at + 1..at + 1, (1..=found).map(|i| Row::Item(Item::Output(i))));
        }
        let s = &mut self.settings;
        s.rows = rows;
        let kept = old.and_then(|r| s.rows.iter().position(|x| *x == r)).filter(|&i| s.selectable_at(i));
        s.cursor.selected = kept.unwrap_or_else(|| s.first_selectable());
        self.dirty = true;
    }

    fn plugin_entry(&self, i: usize) -> Option<&PluginEntry> {
        self.settings.plugins.entries.get(i)
    }

    /// Plugin number `plugin` of the player stopped on its own: its row says so until the next
    /// start, and its settings page is gone.
    pub(crate) fn settings_plugin_stopped(&mut self, plugin: usize, why: &str) {
        self.settings.plugins.forms.remove(&plugin);
        if self.settings.plugins.page.as_ref().is_some_and(|p| p.plugin == plugin) {
            self.settings.plugins.page = None;
            self.dirty = true;
        }
        let Some(id) = self.plugins.get(plugin).map(|p| p.id().to_owned()) else { return };
        let entries = &mut self.settings.plugins.entries;
        // Only a plugin loaded from its folder: an in-process one may have the same id.
        if let Some(e) = entries.iter_mut().find(|e| e.state == LoadState::Loaded && e.key.eq_ignore_ascii_case(&id)) {
            e.stopped = Some(why.to_owned());
            self.dirty = true;
        }
    }

    /// The player's number for plugin `i` of the section, when it loaded here.
    fn plugin_number(&self, i: usize) -> Option<usize> {
        let e = self.plugin_entry(i).filter(|e| e.state == LoadState::Loaded)?;
        self.plugins.iter().position(|p| p.id().eq_ignore_ascii_case(&e.key))
    }

    /// Plugin `i`'s settings page, when it runs here and gave one.
    fn plugin_form(&self, i: usize) -> Option<&Form> {
        if self.plugin_entry(i)?.stopped.is_some() {
            return None;
        }
        self.settings.plugins.forms.get(&self.plugin_number(i)?)
    }

    /// DLL plugin number `plugin` gave its settings page: kept, and shown at once when its page
    /// is open (what was typed there stays, as in a plugin's mode).
    pub(crate) fn settings_plugin_form(&mut self, plugin: usize, form: Form) {
        let info = &mut self.settings.plugins;
        if let Some(page) = info.page.as_mut().filter(|p| p.plugin == plugin) {
            if let Some(entry) = info.entries.iter().find(|e| e.key == page.key) {
                page.view.set(page_screen(entry, form.clone()));
            }
        }
        info.forms.insert(plugin, form);
        if self.settings.open {
            self.dirty = true;
        }
    }

    /// Opens plugin `i`'s settings page. False when it has none.
    pub(super) fn open_plugin_page(&mut self, i: usize) -> bool {
        let (Some(plugin), Some(form)) = (self.plugin_number(i), self.plugin_form(i).cloned()) else { return false };
        let Some(entry) = self.plugin_entry(i) else { return false };
        let mut view = BlockView::new();
        // Its hints name no mode: Settings is not one.
        view.set_next_mode("");
        view.set(page_screen(entry, form));
        let key = entry.key.clone();
        self.settings.plugins.page = Some(PluginPage { plugin, key, view });
        self.dirty = true;
        true
    }

    /// The screen of the plugin's settings page or the marketplace while one is open, for the
    /// status line (its keys) and the question box.
    pub fn plugin_page_view(&self) -> Option<&BlockView> {
        let plugins = &self.settings.plugins;
        if !self.settings.open {
            return None;
        }
        plugins.market.as_ref().map(|m| &m.view).or_else(|| plugins.page.as_ref().map(|p| &p.view))
    }

    /// Whether a plugin's settings page, or the marketplace, is open: a building block screen
    /// whose keys are on the status line.
    pub fn plugin_page_open(&self) -> bool {
        self.settings.open && (self.settings.plugins.page.is_some() || self.settings.plugins.market.is_some())
    }

    /// The title row while a plugin's settings page is open ("Settings › Plugins › <its name>"),
    /// or the marketplace.
    pub fn plugin_page_title(&self) -> Option<String> {
        if let Some(title) = self.market_title() {
            return Some(title);
        }
        let page = self.settings.plugins.page.as_ref().filter(|_| self.settings.open)?;
        let name = self.settings.plugins.entries.iter().find(|e| e.key == page.key).map_or("Plugin", |e| e.name.as_str());
        Some(format!("Settings › Plugins › {name}"))
    }

    /// A key while a plugin's settings page is open: its form takes it, as in a plugin's mode.
    /// Enter sends the values to the plugin as [`Event::Settings`], and Esc goes back to the
    /// section. False when no page is open, for Settings' own Ctrl or Alt character keys, and
    /// while the keys overlay or a question is over the page, which takes every key first. The
    /// marketplace takes keys the same way (see [`super::market`]).
    pub(crate) fn plugin_page_key(&mut self, key: KeyEvent) -> bool {
        if !self.settings.open || self.settings.keys.is_some() || self.settings.confirm.is_some() {
            return false;
        }
        if self.settings.plugins.market.is_some() {
            return self.market_key(key);
        }
        let Some(page) = self.settings.plugins.page.as_mut() else { return false };
        let plugin = page.plugin;
        match page.view.key(key) {
            KeyOutcome::Ignored if goes_to_settings(&key) => return false,
            KeyOutcome::Ignored => {}
            KeyOutcome::Send(Event::Back) => self.settings.plugins.page = None,
            KeyOutcome::Send(Event::Form { values, .. }) => {
                if !self.send_to_plugin(plugin, Event::Settings { values }) {
                    self.status = Some("The plugin could not be reached.".into());
                }
            }
            KeyOutcome::Handled | KeyOutcome::Send(_) => {}
        }
        self.dirty = true;
        true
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
    /// author; or why it did not load. A newer version in the plugin list is named last.
    pub(super) fn plugin_value(&self, i: usize) -> (String, Tone) {
        let Some(e) = self.plugin_entry(i) else { return (String::new(), Tone::Muted) };
        if e.removed {
            return ("Removed: it goes at the next start".into(), Tone::Warn);
        }
        let with_details = |state: &str| {
            let mut text = state.to_string();
            for detail in [&e.version, &e.author].into_iter().filter(|d| !d.is_empty()) {
                text.push_str(" · ");
                text.push_str(detail);
            }
            text
        };
        let (mut text, tone) = match (self.plugin_off(&e.key), &e.state) {
            (false, LoadState::Failed(why)) => return (format!("Could not load: {why}"), Tone::Muted),
            (true, LoadState::Loaded) => ("Off at the next start".into(), Tone::Warn),
            (true, _) => (with_details("Off"), Tone::Off),
            (false, LoadState::Loaded) if e.stopped.is_some() => (with_details("Stopped"), Tone::Warn),
            (false, LoadState::Loaded) => (with_details("On"), Tone::On),
            (false, LoadState::Off) => ("On at the next start".into(), Tone::On),
            (false, LoadState::NotHere) => (with_details("Not running here"), Tone::Muted),
            (false, LoadState::NextStart) => (with_details("From the next start"), Tone::Warn),
        };
        if let Some(version) = self.plugin_update(i) {
            text.push_str(&format!(" · update {version} (u)"));
        }
        (text, tone)
    }

    /// The line under the page for plugin `i`: why it did not load, why it stopped, why it does
    /// not run here, or what it is.
    pub(super) fn plugin_about(&self, i: usize) -> String {
        let Some(e) = self.plugin_entry(i) else { return String::new() };
        if e.removed {
            return "Removed here: it goes the next time Prestissimo starts.".into();
        }
        let about = super::sentence(&self.plugin_about_now(i, e));
        match self.plugin_update(i) {
            Some(version) => format!("Version {version} is out. u updates it. {about}"),
            None => about,
        }
    }

    fn plugin_about_now(&self, i: usize, e: &PluginEntry) -> String {
        let off = self.plugin_off(&e.key);
        match (&e.state, &e.stopped) {
            (LoadState::NextStart, _) if !off => "Installed or updated here: it runs from the next time Prestissimo starts. x removes it (asked first).".into(),
            (LoadState::Failed(why), _) if !off => format!("{} Enter turns it off.", super::sentence(why)),
            (LoadState::Loaded, Some(why)) if !off => format!("{} It starts again the next time Prestissimo starts. Enter turns it off.", super::sentence(why)),
            (LoadState::NotHere, _) => {
                "Plugins run in the Prestissimo that has remote control, and another one has it. Enter turns this one on or off from the next start".into()
            }
            _ if self.plugin_form(i).is_some() => {
                let keys = "Enter opens its settings; Space turns it on or off from the next start";
                match e.description.trim().trim_end_matches('.') {
                    "" => keys.into(),
                    what => format!("{what}. {keys}"),
                }
            }
            _ if e.description.trim().is_empty() => Item::Plugin(i).about().into(),
            _ => format!("{}. Enter turns it on or off from the next start; x removes it", e.description.trim().trim_end_matches('.')),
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
