//! Settings › Plugins › Marketplace (see crate::app::settings): the plugin list, to browse,
//! search, install and update plugins, and the Plugins section's update marks.
//!
//! - The list is fetched only when it is asked for: "Browse plugins" asks the settings worker for
//!   it ([`Request::PluginIndex`] with `fetch`), which gives the one kept on this PC while it is
//!   under a day old (prestissimo_pluginhost's market). Opening Settings asks once for the list
//!   kept (never the network), for the Plugins section's marks: a plugin with a newer version in
//!   the list says so, and `u` on it updates it. Nothing else asks, and nothing on this thread
//!   waits for an answer.
//! - The marketplace is a building block screen the player draws, as a plugin's settings page is:
//!   a list of every plugin (its name, and on the right "installed", "update <version>" or its
//!   author), searched as you type with `/`, `i` installs and `u` updates the plugin under the
//!   cursor, Enter shows its details, and Esc goes back. Every key goes to it but Settings' own
//!   Ctrl or Alt character keys (Alt+, Alt+? Alt+digits).
//! - Installing, updating and removing run on the settings worker. Each says what it is doing at
//!   once, then what the worker said, and Settings lists the plugins folder anew: a plugin
//!   installed, updated or removed here takes effect at the next start
//!   ([`LoadState::NextStart`]). One that could not be changed keeps what it was.
//! - A plugin in the list is an update for one installed only when it comes from the repository
//!   the installed one came from, also under a new address once that repository was renamed
//!   (prestissimo_pluginhost's market, source.rs). Another repository's plugin with the same id
//!   is never offered as an update, and is not installed over it: the marketplace says to remove
//!   the installed one first.
//!
//! A child module of settings (declared there), like settings_plugins.rs.

use super::plugins::{goes_to_settings, PluginEntry};
use super::{ago, Request};
use crate::app::blocks::{BlockView, KeyOutcome};
use crate::app::App;
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use crate::plugins_dll::{plugin_key, LoadState};
use crossterm::event::KeyEvent;
use prestissimo_plugin::{Action, Body, Event, Line, List, Row, Screen, Search, Section, Span, Tone};
use prestissimo_pluginhost::market::{newer, Fetched, IndexEntry, Source};
use prestissimo_pluginhost::Found;
use std::time::SystemTime;

/// The list's id in the marketplace's screen.
const LIST: &str = "market";

/// The marketplace, while it is open.
pub struct MarketPage {
    /// Its screen, as moved through and searched.
    pub view: BlockView,
    /// The plugin list shown; None while it is being fetched.
    fetched: Option<Fetched>,
    /// Why the list could not be fetched, when it could not.
    failed: Option<String>,
    /// The plugin whose details show, by id.
    detail: Option<String>,
}

/// Rows for a plugin list, as the marketplace shows them.
fn rows(fetched: &Fetched, entries: &[PluginEntry], working: &[String]) -> Vec<Row> {
    fetched
        .index
        .plugins
        .iter()
        .map(|p| {
            let detail = if working.iter().any(|w| *w == p.id) {
                Some("working...".to_owned())
            } else {
                match installed(entries, &p.id) {
                    Some(e) if !e.home.lists(p) => Some(elsewhere(e).to_owned()),
                    Some(e) if newer(&p.version, &e.version) => Some(format!("update {}", p.version)),
                    Some(_) => Some("installed".to_owned()),
                    None => (!p.author.is_empty()).then(|| p.author.clone()),
                }
            };
            Row { id: p.id.clone(), text: p.name.clone(), detail, mark: None, dim: false, search: Some(format!("{} {} {} {}", p.name, p.id, p.author, p.description)), ..Row::default() }
        })
        .collect()
}

/// The plugin with this id as Settings lists it, when it is installed (and not removed).
fn installed<'a>(entries: &'a [PluginEntry], id: &str) -> Option<&'a PluginEntry> {
    entries.iter().find(|e| e.key == id && !e.removed && !matches!(e.state, LoadState::Failed(_)))
}

fn text(lines: &[(&str, Tone)]) -> Body {
    Body::Text(lines.iter().map(|(t, tone)| Line { spans: vec![Span { text: (*t).to_owned(), tone: *tone }] }).collect())
}

/// Where an installed plugin that is not the listed one came from: "installed by hand" (it has
/// no record of coming from anywhere) or "from another repository".
pub(super) fn elsewhere(e: &PluginEntry) -> &'static str {
    if e.source.is_none() {
        "installed by hand"
    } else {
        "from another repository"
    }
}

/// What the marketplace says when the list's plugin `p` has the id of another plugin installed
/// here: it is not this plugin, and `i` replaces it (asked first).
fn other_installed(p: &IndexEntry, e: &PluginEntry) -> String {
    format!("{} is installed with the id {}, {}: it is not this plugin. i replaces it with the listed one (asked first).", e.name, p.id, elsewhere(e))
}

/// "2,000 plugins", "1 plugin".
fn count(n: usize) -> String {
    format!("{} plugin{}", super::grouped(n), if n == 1 { "" } else { "s" })
}

/// The actions on a plugin: on the row under the cursor in the list, or on the plugin a details
/// page shows.
fn actions(on_row: bool) -> Vec<Action> {
    vec![Action { key: 'i', label: "install".into(), on_row }, Action { key: 'u', label: "update".into(), on_row }]
}

/// The marketplace's screen as things stand: fetching, why it could not, the list, or a plugin's
/// details. `cursor` puts the list's cursor on that plugin as it first shows.
fn screen(page: &MarketPage, entries: &[PluginEntry], working: &[String], cursor: Option<String>, now: SystemTime) -> Screen {
    let back = |to: &str| Some(to.to_owned());
    let Some(fetched) = &page.fetched else {
        let body = match &page.failed {
            Some(why) => text(&[(why, Tone::Warn), ("", Tone::Normal), ("Esc goes back; Browse plugins tries again.", Tone::Muted)]),
            None => text(&[("Fetching the list of plugins...", Tone::Muted)]),
        };
        return Screen { header: None, body, actions: Vec::new(), back: back("plugins"), ..Screen::default() };
    };
    if let Some(entry) = page.detail.as_deref().and_then(|id| fetched.index.get(id)) {
        return details(entry, installed(entries, &entry.id), working.iter().any(|w| *w == entry.id));
    }
    let n = fetched.index.plugins.len();
    let header = if fetched.stale {
        let age = now.duration_since(fetched.at).map_or(0, |d| d.as_secs());
        format!("{}, from the list fetched {}: it could not be fetched now", count(n), ago(age))
    } else {
        count(n)
    };
    if n == 0 {
        return Screen { header: Some(header), body: text(&[("No plugins are listed yet.", Tone::Muted)]), actions: Vec::new(), back: back("plugins"), ..Screen::default() };
    }
    let list = List { id: LIST.into(), sections: vec![Section { title: None, rows: rows(fetched, entries, working) }], search: Search::Local, cursor, ..List::default() };
    Screen { header: Some(header), body: Body::List(list), actions: actions(true), back: back("plugins"), ..Screen::default() }
}

/// A plugin's details as wrapped text: its name, author, description, repository, then its version
/// and the one installed, in full sentences, and its API.
fn details(p: &IndexEntry, installed: Option<&PluginEntry>, working: bool) -> Screen {
    let version = match installed {
        Some(e) if !e.home.lists(p) => {
            format!("Version {}. A plugin with the id {} was {}. i replaces it with this one (asked first).", p.version, p.id, if e.source.is_none() { "installed by hand" } else { "installed from another repository" })
        }
        Some(e) if e.version == p.version => format!("Version {}. It is installed.", p.version),
        Some(e) => format!("Version {}. Version {} is installed.", p.version, e.version),
        None => format!("Version {}.", p.version),
    };
    let mut lines: Vec<(String, Tone)> = vec![(p.name.clone(), Tone::Bold)];
    if !p.author.is_empty() {
        lines.push((format!("by {}", p.author), Tone::Muted));
    }
    lines.push((String::new(), Tone::Normal));
    if !p.description.is_empty() {
        lines.push((p.description.clone(), Tone::Normal));
    }
    lines.push((p.repository.clone(), Tone::Muted));
    lines.push((String::new(), Tone::Normal));
    lines.push((version, Tone::Normal));
    lines.push((format!("Plugin API {}.", p.api), Tone::Muted));
    if working {
        lines.push((String::new(), Tone::Normal));
        lines.push(("Working...".to_owned(), Tone::Accent));
    }
    let body = Body::Text(lines.into_iter().map(|(t, tone)| Line { spans: vec![Span { text: t, tone }] }).collect());
    Screen { header: None, body, actions: actions(false), back: Some("marketplace".into()), ..Screen::default() }
}

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// Opening Settings: the plugin list kept on this PC is asked for once, for the Plugins
    /// section's update marks. Never the network.
    pub(super) fn ask_kept_plugin_list(&mut self) {
        if self.settings.plugins.index_asked || !self.settings.plugins.shown || self.settings.worker.is_none() {
            return;
        }
        self.settings.plugins.index_asked = true;
        self.ask_plugin_list(false);
    }

    fn ask_plugin_list(&mut self, fetch: bool) -> bool {
        let asked = self.ask_settings_worker(Request::PluginIndex { fetch });
        if asked {
            self.settings.plugins.asked.push_back(fetch);
        }
        asked
    }

    /// "Browse plugins": the marketplace opens, and the plugin list is asked for (the one kept
    /// while it is under a day old, otherwise fetched).
    pub(super) fn open_market(&mut self) {
        if self.settings.plugins.folder.is_none() {
            self.status = Some("The plugins folder is not known: %LOCALAPPDATA% is not set to a full path".into());
            return;
        }
        if !self.ask_plugin_list(true) {
            return;
        }
        let mut view = BlockView::new();
        // Its hints name no mode: Settings is not one.
        view.set_next_mode("");
        self.settings.plugins.market = Some(MarketPage { view, fetched: None, failed: None, detail: None });
        self.show_market(None);
    }

    /// Whether the marketplace is open.
    pub fn market_open(&self) -> bool {
        self.settings.open && self.settings.plugins.market.is_some()
    }

    /// The marketplace's screen, set afresh from what Settings knows.
    fn show_market(&mut self, cursor: Option<String>) {
        let plugins = &mut self.settings.plugins;
        let Some(page) = plugins.market.as_mut() else { return };
        let screen = screen(page, &plugins.entries, &plugins.working, cursor, SystemTime::now());
        page.view.set(screen);
        self.dirty = true;
    }

    /// The worker's answer to [`Request::PluginIndex`]. A list kept or fetched gives the update
    /// marks; the answer to "Browse plugins" fills the marketplace.
    pub(super) fn plugin_list_came(&mut self, list: Result<Fetched, String>) {
        let plugins = &mut self.settings.plugins;
        let fetch = plugins.asked.pop_front().unwrap_or(true);
        if let Ok(fetched) = &list {
            plugins.index = Some(fetched.clone());
        }
        if fetch {
            if let Some(page) = plugins.market.as_mut().filter(|p| p.fetched.is_none()) {
                match list {
                    Ok(fetched) => page.fetched = Some(fetched),
                    Err(why) => page.failed = Some(why),
                }
                self.show_market(None);
            }
        }
        self.dirty = true;
    }

    /// A key while the marketplace is open: its screen takes it. False when it is not open, for
    /// Settings' own Ctrl or Alt character keys ([`super::plugins::goes_to_settings`]), and while
    /// the keys overlay or a question is open. Every other key stays here, also one the screen has
    /// no use for: Settings' cursor is still on "Browse plugins" under it, so Space or Enter there
    /// would open the marketplace again, and `h` or Backspace would close Settings. Esc goes back.
    pub(super) fn market_key(&mut self, key: KeyEvent) -> bool {
        if !self.settings.open || self.settings.keys.is_some() || self.settings.confirm.is_some() {
            return false;
        }
        let Some(page) = self.settings.plugins.market.as_mut() else { return false };
        let outcome = page.view.key(key);
        let detail = page.detail.clone();
        match outcome {
            KeyOutcome::Ignored => {
                if goes_to_settings(&key) {
                    return false;
                }
            }
            KeyOutcome::Send(Event::Back) => match detail {
                Some(id) => {
                    if let Some(page) = self.settings.plugins.market.as_mut() {
                        page.detail = None;
                    }
                    self.show_market(Some(id));
                }
                None => self.settings.plugins.market = None,
            },
            KeyOutcome::Send(Event::Row { list, row }) if list == LIST => {
                if let Some(page) = self.settings.plugins.market.as_mut() {
                    page.detail = Some(row);
                }
                self.show_market(None);
            }
            KeyOutcome::Send(Event::Action { key, row }) => {
                if let Some(id) = row.or(detail) {
                    match key {
                        'i' => self.install_from_market(&id),
                        'u' => self.update_from_market(&id),
                        _ => {}
                    }
                }
            }
            KeyOutcome::Handled | KeyOutcome::Send(_) => {}
        }
        self.dirty = true;
        true
    }

    /// The plugin list's entry for `id`: from the marketplace's list, or the one Settings holds.
    fn listed(&self, id: &str) -> Option<IndexEntry> {
        let plugins = &self.settings.plugins;
        let from = plugins.market.as_ref().and_then(|p| p.fetched.as_ref()).or(plugins.index.as_ref())?;
        from.index.get(id).cloned()
    }

    /// Says `text` on the status line.
    fn market_says(&mut self, text: String) {
        self.background_status(text);
        self.dirty = true;
    }

    fn install_from_market(&mut self, id: &str) {
        let Some(p) = self.listed(id) else { return };
        if let Some(e) = installed(&self.settings.plugins.entries, id) {
            if !e.home.lists(&p) {
                let ask = super::Confirm::ReplacePlugin { key: id.to_owned(), name: e.name.clone(), how: elsewhere(e) };
                self.settings.confirm = Some(ask);
                self.dirty = true;
                return;
            }
            let said = if newer(&p.version, &e.version) {
                format!("{} {} is installed: u updates it to {}.", p.name, e.version, p.version)
            } else {
                format!("{} is installed already.", p.name)
            };
            return self.market_says(said);
        }
        self.start_plugin_work(Request::InstallPlugin(id.to_owned()), id, format!("Installing {}...", p.name));
    }

    fn update_from_market(&mut self, id: &str) {
        let Some(p) = self.listed(id) else { return };
        match installed(&self.settings.plugins.entries, id) {
            None => self.market_says(format!("{} is not installed: i installs it.", p.name)),
            Some(e) if !e.home.lists(&p) => {
                let said = other_installed(&p, e);
                self.market_says(said);
            }
            Some(e) if !newer(&p.version, &e.version) => self.market_says(format!("{} {} is the newest.", p.name, e.version)),
            Some(_) => self.start_plugin_work(Request::UpdatePlugin(id.to_owned()), id, format!("Updating {}...", p.name)),
        }
    }

    /// Hands an install, an update or a removal of plugin `id` to the worker, once at a time per
    /// plugin, and says `doing` meanwhile.
    pub(super) fn start_plugin_work(&mut self, request: Request, id: &str, doing: String) {
        if self.settings.plugins.working.iter().any(|w| w == id) {
            return self.market_says("One moment: that plugin is being changed already.".into());
        }
        if self.ask_settings_worker(request) {
            self.settings.plugins.working.push(id.to_owned());
            self.market_says(doing);
            self.show_market(None);
        }
    }

    /// The newer version of plugin `i` of the Plugins section that the plugin list holds from the
    /// repository the plugin came from, if any.
    pub(super) fn plugin_update(&self, i: usize) -> Option<&str> {
        let e = self.settings.plugins.entries.get(i).filter(|e| !e.removed && !matches!(e.state, LoadState::Failed(_)))?;
        let listed = self.settings.plugins.index.as_ref()?.index.listed_from(&e.key, &e.home)?;
        newer(&listed.version, &e.version).then_some(listed.version.as_str())
    }

    /// `u` on plugin `i` of the Plugins section: updated when the plugin list has a newer version
    /// from the repository it came from. Otherwise the status line says why not.
    pub(super) fn update_plugin_row(&mut self, i: usize) {
        let Some(e) = self.settings.plugins.entries.get(i).cloned() else { return };
        if self.plugin_update(i).is_some() {
            return self.start_plugin_work(Request::UpdatePlugin(e.key.clone()), &e.key, format!("Updating {}...", e.name));
        }
        let (name, key) = (&e.name, &e.key);
        self.status = Some(match (&self.settings.plugins.index, &e.source) {
            (None, _) => format!("No plugin list is kept on this PC yet: Browse plugins fetches it, and shows whether {name} has a newer version"),
            (Some(list), _) if list.index.listed_from(key, &e.home).is_some() => format!("{name} {} is the newest in the plugin list", e.version),
            (Some(_), Some(Source::Repo(_))) => format!("{name} came from its repository: `prestissimo plugin update {key}` updates it from there"),
            (Some(list), _) if list.index.get(key).is_some() => format!("The plugin list's {key} is another plugin, from elsewhere, so it is no update for {name}"),
            (Some(_), Some(Source::List { .. })) => format!("{name} is no longer in the plugin list, so it is not updated"),
            (Some(_), None) => format!("{name} was installed by hand and is not in the plugin list, so it is not updated here"),
        });
        self.dirty = true;
    }

    /// The worker installed, updated or removed plugin `id` (or could not): what it said is
    /// shown, and the plugins folder as it found it after is listed. The plugin changed takes
    /// effect at the next start.
    pub(super) fn plugin_changed(&mut self, id: String, said: Result<String, String>, found: Option<Vec<Found>>) {
        self.settings.plugins.working.retain(|w| *w != id);
        if let Some(found) = found {
            // One that could not be changed keeps what it was (it still runs, if it ran).
            self.relist_plugins(said.is_ok().then_some(id.as_str()), found);
        }
        self.market_says(said.unwrap_or_else(|why| why));
        self.show_market(None);
    }

    /// The Plugins section from the plugins folder as found after plugin `changed` changed: each
    /// folder keeps what became of it at the start, but the one changed (and any new one), which
    /// takes effect at the next start. The one changed, gone from the folder while it was running
    /// (here or in another Prestissimo), is listed as removed until then. With nothing changed,
    /// each keeps what it was. The cursor stays on the plugin it was on.
    fn relist_plugins(&mut self, changed: Option<&str>, found: Vec<Found>) {
        let old = std::mem::take(&mut self.settings.plugins.entries);
        let on = self.settings.rows.get(self.settings.cursor.selected).and_then(|r| match r {
            super::Row::Item(super::Item::Plugin(i)) => old.get(*i).map(|e| e.key.clone()),
            _ => None,
        });
        let mut entries: Vec<PluginEntry> = found
            .iter()
            .map(|f| {
                let key = plugin_key(f);
                let before = old.iter().find(|e| e.key == key && !e.removed).filter(|_| Some(key.as_str()) != changed);
                let state = before.map_or(LoadState::NextStart, |e| e.state.clone());
                let mut entry = super::plugins::entry_of(f, state);
                entry.stopped = before.and_then(|e| e.stopped.clone());
                entry
            })
            .collect();
        for e in old {
            let listed = entries.iter().any(|n| n.key == e.key);
            let running = matches!(e.state, LoadState::Loaded | LoadState::NextStart);
            if !listed && (e.removed || (Some(e.key.as_str()) == changed && running)) {
                entries.push(PluginEntry { state: LoadState::NextStart, removed: true, ..e });
            }
        }
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        let now = on.and_then(|key| entries.iter().position(|e| e.key == key));
        self.settings.plugins.entries = entries;
        self.rebuild_settings_rows();
        if let Some(i) = now {
            if let Some(row) = self.settings.rows.iter().position(|r| *r == super::Row::Item(super::Item::Plugin(i))) {
                self.settings.cursor.selected = row;
            }
        }
    }

    /// `x` on plugin `i` of the Plugins section: asked first, naming the plugin by its key.
    pub(super) fn ask_remove_plugin(&mut self, i: usize) {
        let Some(e) = self.settings.plugins.entries.get(i) else { return };
        if e.removed {
            self.status = Some(format!("{} is removed already: it goes once Prestissimo restarts (quit it with q or from its icon, then open it again)", e.name));
        } else {
            self.settings.confirm = Some(super::Confirm::RemovePlugin { key: e.key.clone(), name: e.name.clone() });
        }
        self.dirty = true;
    }

    /// The plugin with this key removed, answered yes: the one asked about, wherever its row is now.
    pub(super) fn remove_plugin_key(&mut self, key: &str) {
        let Some(e) = self.settings.plugins.entries.iter().find(|e| e.key == key && !e.removed).cloned() else {
            self.status = Some("That plugin is no longer in the plugins folder".into());
            self.dirty = true;
            return;
        };
        self.start_plugin_work(Request::RemovePlugin(e.key.clone()), &e.key, format!("Removing {}...", e.name));
    }

    /// The plugin with this key replaced by the listed one, answered yes: the worker removes and
    /// installs under one hold of the plugins folder.
    pub(super) fn replace_plugin_key(&mut self, key: &str, name: &str) {
        self.start_plugin_work(Request::ReplacePlugin(key.to_owned()), key, format!("Replacing {name}..."));
    }

    /// The title row while the marketplace is open.
    pub(super) fn market_title(&self) -> Option<String> {
        self.market_open().then(|| "Settings › Plugins › Marketplace".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::settings::{start_with, Item, Jobs, Row as PageRow};
    use crate::app::View;
    use crate::catalog::FakeCatalog;
    use crate::engine::RecordingEngine;
    use crate::inbox::inbox;
    use crate::setup::ai_clients::{Assistant, Status};
    use crate::state::Saved;
    use crossterm::event::{KeyCode, KeyModifiers};
    use prestissimo_pluginhost::market::Index;
    use prestissimo_pluginhost::Manifest;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    type TestApp = App<FakeCatalog, RecordingEngine>;
    const W: u16 = 200;
    const H: u16 = 60;

    fn manifest(id: &str, version: &str) -> Manifest {
        Manifest::parse(&format!("id = \"{id}\"\nname = \"Plugin {id}\"\nversion = \"{version}\"\napi = 1\nauthor = \"someone\"\ndescription = \"What {id} does\"\nrepository = \"https://github.com/someone/{id}\"\n")).unwrap()
    }

    /// Plugin `id` in the plugins folder, installed from the plugin list (from someone's repository).
    fn found(id: &str, version: &str) -> Found {
        Found { dir: PathBuf::from(format!(r"C:\plugins\{id}")), manifest: Ok(manifest(id, version)), source: Some(Source::List { repository: format!("https://github.com/someone/{id}"), repo_id: None }) }
    }

    fn listed(id: &str, version: &str) -> IndexEntry {
        IndexEntry {
            id: id.into(),
            name: format!("Plugin {id}"),
            author: "someone".into(),
            description: format!("What {id} does"),
            repository: format!("https://github.com/someone/{id}"),
            repo_id: None,
            version: version.into(),
            api: 1,
            manifest: format!("https://github.com/someone/{id}/releases/download/v{version}/manifest.toml"),
            dll: format!("https://github.com/someone/{id}/releases/download/v{version}/{id}.dll"),
            sha256: "0".repeat(64),
        }
    }

    fn list_of(plugins: Vec<IndexEntry>) -> Result<Fetched, String> {
        Ok(Fetched { index: Index { version: 1, generated: String::new(), plugins }, at: SystemTime::now(), stale: false })
    }

    /// The settings worker's jobs for the marketplace: a plugin list and a plugins folder held
    /// here, and each call noted with the thread it ran on.
    #[derive(Clone)]
    struct MarketJobs {
        calls: Arc<Mutex<Vec<(String, String)>>>,
        list: Arc<Mutex<Result<Fetched, String>>>,
        folder: Arc<Mutex<Vec<Found>>>,
        /// How long fetching the list takes.
        slow: Duration,
        /// Why installing, updating and removing fail, when they do: then nothing changes.
        refuse: Arc<Mutex<Option<String>>>,
    }

    impl MarketJobs {
        fn new(list: Result<Fetched, String>, folder: Vec<Found>) -> MarketJobs {
            MarketJobs { calls: Arc::default(), list: Arc::new(Mutex::new(list)), folder: Arc::new(Mutex::new(folder)), slow: Duration::ZERO, refuse: Arc::default() }
        }

        fn note(&self, call: String) {
            let thread = std::thread::current().name().unwrap_or("").to_owned();
            self.calls.lock().unwrap().push((call, thread));
        }

        /// The calls about plugins, in order.
        fn asked(&self) -> Vec<String> {
            self.calls.lock().unwrap().iter().map(|(c, _)| c.clone()).collect()
        }

        fn version_listed(&self, id: &str) -> String {
            self.list.lock().unwrap().as_ref().ok().and_then(|f| f.index.get(id).map(|e| e.version.clone())).unwrap_or_default()
        }
    }

    impl Jobs for MarketJobs {
        fn account(&mut self) -> (bool, Option<Result<(String, String), String>>) {
            (false, None)
        }
        fn assistants(&mut self) -> Vec<(Assistant, Status)> {
            Vec::new()
        }
        fn connect(&mut self, _a: Assistant) -> Result<String, String> {
            Err("not here".into())
        }
        fn disconnect(&mut self, _a: Assistant) -> Result<String, String> {
            Err("not here".into())
        }
        fn sign_out(&mut self) -> Result<String, String> {
            Err("not here".into())
        }
        fn latest_release(&mut self) -> Result<(u16, String), String> {
            Err("not here".into())
        }
        fn copy(&mut self, _text: &str) -> crate::clipboard::Outcome {
            crate::clipboard::Outcome::Failed(crate::clipboard::Failure::new(crate::clipboard::Reason::Unavailable, 0))
        }
        fn open(&mut self, _target: &str) -> Result<(), String> {
            Err("not here".into())
        }
        fn plugin_index(&mut self, fetch: bool) -> Result<Fetched, String> {
            self.note(format!("plugin list, fetch {fetch}"));
            if fetch {
                std::thread::sleep(self.slow);
            }
            self.list.lock().unwrap().clone()
        }
        fn install_plugin(&mut self, id: &str) -> Result<String, String> {
            self.note(format!("install {id}"));
            if let Some(why) = self.refuse.lock().unwrap().clone() {
                return Err(why);
            }
            let version = self.version_listed(id);
            self.folder.lock().unwrap().push(found(id, &version));
            Ok(format!("Installed Plugin {id} {version}. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again)."))
        }
        fn update_plugin(&mut self, id: &str) -> Result<String, String> {
            self.note(format!("update {id}"));
            if let Some(why) = self.refuse.lock().unwrap().clone() {
                return Err(why);
            }
            let version = self.version_listed(id);
            let mut folder = self.folder.lock().unwrap();
            let before = folder.iter().position(|f| f.manifest.as_ref().is_ok_and(|m| m.id == id)).unwrap();
            let old = folder[before].manifest.as_ref().unwrap().version.clone();
            folder[before] = found(id, &version);
            Ok(format!("Updated Plugin {id} from {old} to {version}. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again)."))
        }
        fn remove_plugin(&mut self, id: &str) -> Result<String, String> {
            self.note(format!("remove {id}"));
            if let Some(why) = self.refuse.lock().unwrap().clone() {
                return Err(why);
            }
            self.folder.lock().unwrap().retain(|f| !f.manifest.as_ref().is_ok_and(|m| m.id == id));
            Ok(format!("Removed Plugin {id}."))
        }
        fn replace_plugin(&mut self, id: &str) -> Result<String, String> {
            self.note(format!("replace {id}"));
            if let Some(why) = self.refuse.lock().unwrap().clone() {
                return Err(why);
            }
            let version = self.version_listed(id);
            let listed = self.list.lock().unwrap().as_ref().ok().and_then(|f| f.index.get(id).cloned()).unwrap();
            let mut folder = self.folder.lock().unwrap();
            folder.retain(|f| !f.manifest.as_ref().is_ok_and(|m| m.id == id));
            folder.push(Found { source: Some(Source::List { repository: listed.repository, repo_id: None }), ..found(id, &version) });
            Ok(format!("Replaced {id} with Plugin {id} {version}. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again)."))
        }
        fn plugins_found(&mut self) -> Vec<Found> {
            self.folder.lock().unwrap().clone()
        }
    }

    /// An app whose Settings has these plugins found at start, and the worker on `jobs`.
    fn market_app(jobs: &MarketJobs, at_start: Vec<(Found, LoadState)>) -> TestApp {
        let mut app = App::new(FakeCatalog::demo(100), RecordingEngine::default(), Saved { view: View::Songs, sidebar: false, ..Saved::default() });
        app.resize(W, H);
        let (notifier, inbox) = inbox();
        app.set_inbox(inbox);
        let worker = start_with(jobs.clone(), notifier);
        app.set_settings_worker(move |r| {
            let _ = worker.send(r);
        });
        app.set_plugins_folder(PathBuf::from(r"C:\plugins"));
        app.set_plugin_status(at_start);
        app
    }

    fn key(app: &mut TestApp, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        app.prepare();
    }

    fn ch(app: &mut TestApp, c: char) {
        key(app, KeyCode::Char(c));
    }

    /// The inbox taken until `done`, for at most 5 seconds.
    fn pump(app: &mut TestApp, what: &str, done: impl Fn(&TestApp) -> bool) {
        let started = Instant::now();
        while !done(app) {
            assert!(started.elapsed() < Duration::from_secs(5), "waited for {what}");
            app.poll_inbox();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn screen(app: &TestApp) -> String {
        let area = Rect::new(0, 0, W, H);
        let mut buf = Buffer::empty(area);
        crate::ui::draw(&mut buf, area, app);
        (0..H).map(|y| (0..W).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect::<Vec<_>>().join("\n")
    }

    /// The line of the screen holding `what`.
    fn line_with(app: &TestApp, what: &str) -> String {
        let text = screen(app);
        text.lines().find(|l| l.contains(what)).unwrap_or_else(|| panic!("no line with {what:?}:\n{text}")).to_owned()
    }

    /// Settings open, with the cursor on `item`.
    fn select(app: &mut TestApp, item: Item) {
        if !app.settings_open() {
            ch(app, ',');
        }
        let at = app.settings.rows.iter().position(|r| *r == PageRow::Item(item)).unwrap_or_else(|| panic!("no {item:?}"));
        app.settings.cursor.selected = at;
        app.dirty = true;
    }

    /// Browse plugins, and the list come.
    fn browse(app: &mut TestApp) {
        select(app, Item::BrowsePlugins);
        key(app, KeyCode::Enter);
        pump(app, "the plugin list", |a| a.settings.plugins.market.as_ref().is_some_and(|m| m.fetched.is_some() || m.failed.is_some()));
    }

    #[test]
    fn the_plugin_list_is_fetched_only_when_the_marketplace_opens() {
        let mut jobs = MarketJobs::new(list_of(vec![listed("alpha", "1.0.0"), listed("beta", "2.0.0")]), vec![found("beta", "1.0.0")]);
        jobs.slow = Duration::from_millis(300);
        let mut app = market_app(&jobs, vec![(found("beta", "1.0.0"), LoadState::Loaded)]);

        // Frames without Settings ask nothing.
        for _ in 0..3 {
            screen(&app);
            app.poll_inbox();
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(jobs.asked(), Vec::<String>::new());

        // Settings opens: the list kept is asked for once, for the update marks.
        ch(&mut app, ',');
        pump(&mut app, "the list kept", |a| a.settings.plugins.index.is_some());
        for _ in 0..3 {
            screen(&app);
            ch(&mut app, ',');
            ch(&mut app, ',');
            app.poll_inbox();
        }
        assert!(app.settings_open());
        select(&mut app, Item::Plugin(0));
        assert!(line_with(&app, "Plugin beta").contains("On · 1.0.0 · someone · update 2.0.0 (u)"), "{}", line_with(&app, "Plugin beta"));
        std::thread::sleep(Duration::from_millis(50));
        app.poll_inbox();
        assert_eq!(jobs.asked(), ["plugin list, fetch false"]);

        // Browse plugins fetches it, off this thread: the key returns at once.
        select(&mut app, Item::BrowsePlugins);
        let started = Instant::now();
        key(&mut app, KeyCode::Enter);
        let took = started.elapsed();
        assert!(took < Duration::from_millis(100), "the key waited {took:?}");
        assert!(screen(&app).contains("Fetching the list of plugins..."), "{}", screen(&app));
        assert!(screen(&app).contains("Settings › Plugins › Marketplace"));
        pump(&mut app, "the list", |a| a.settings.plugins.market.as_ref().is_some_and(|m| m.fetched.is_some()));
        for _ in 0..3 {
            screen(&app);
            key(&mut app, KeyCode::Down);
            app.poll_inbox();
        }
        std::thread::sleep(Duration::from_millis(50));
        app.poll_inbox();
        assert_eq!(jobs.asked(), ["plugin list, fetch false", "plugin list, fetch true"]);
        let threads: Vec<String> = jobs.calls.lock().unwrap().iter().map(|(_, t)| t.clone()).collect();
        assert!(threads.iter().all(|t| t == "settings"), "every call on the settings worker: {threads:?}");
        assert!(line_with(&app, "Plugin alpha").contains("someone"));
        assert!(line_with(&app, "Plugin beta").contains("update 2.0.0"));
    }

    #[test]
    fn i_installs_and_u_updates_the_plugin_under_the_cursor_and_settings_lists_it_for_the_next_start() {
        let jobs = MarketJobs::new(list_of(vec![listed("alpha", "1.0.0"), listed("beta", "2.0.0")]), vec![found("beta", "1.0.0")]);
        let mut app = market_app(&jobs, vec![(found("beta", "1.0.0"), LoadState::Loaded)]);
        browse(&mut app);
        assert!(screen(&app).contains("2 plugins"), "{}", screen(&app));

        // The cursor starts on Alpha: i installs it.
        ch(&mut app, 'i');
        assert!(screen(&app).contains("Installing Plugin alpha..."), "{}", screen(&app));
        pump(&mut app, "the install", |a| a.settings.plugins.working.is_empty());
        assert!(screen(&app).contains("Installed Plugin alpha 1.0.0. It starts once Prestissimo restarts (quit it with q or from its icon, then open it again)."), "{}", screen(&app));
        assert!(line_with(&app, "Plugin alpha").contains("installed"));
        ch(&mut app, 'i');
        assert!(screen(&app).contains("Plugin alpha is installed already."));

        // Down to Beta: u updates it.
        key(&mut app, KeyCode::Down);
        ch(&mut app, 'u');
        assert!(screen(&app).contains("Updating Plugin beta..."));
        pump(&mut app, "the update", |a| a.settings.plugins.working.is_empty());
        assert!(screen(&app).contains("Updated Plugin beta from 1.0.0 to 2.0.0."), "{}", screen(&app));
        assert!(line_with(&app, "Plugin beta").contains("installed"));
        assert_eq!(jobs.asked(), ["plugin list, fetch false", "plugin list, fetch true", "install alpha", "update beta"]);

        // Enter shows a plugin's details; Esc goes back to the list, on its row.
        key(&mut app, KeyCode::Enter);
        let text = screen(&app);
        assert!(text.contains("What beta does") && text.contains("https://github.com/someone/beta") && text.contains("Version 2.0.0. It is installed.") && text.contains("Plugin API 1"), "{text}");
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.settings.plugins.market.as_ref().unwrap().view.selected_row(), Some("beta"));

        // Esc again: Settings lists both for the next start.
        key(&mut app, KeyCode::Esc);
        assert!(app.settings.plugins.market.is_none());
        let alpha = line_with(&app, "Plugin alpha");
        assert!(alpha.contains("On after a restart · 1.0.0 · someone"), "{alpha}");
        let beta = line_with(&app, "Plugin beta");
        assert!(beta.contains("On after a restart · 2.0.0 · someone") && !beta.contains("update"), "{beta}");
        // The line under the page says what restarts it.
        select(&mut app, Item::Plugin(0));
        let about = app.settings_about();
        assert!(about.contains("it runs once Prestissimo restarts (quit it with q or from its icon, then open it again). x removes it (asked first)."), "{about}");
    }

    #[test]
    fn removing_is_asked_first() {
        let jobs = MarketJobs::new(list_of(vec![listed("beta", "1.0.0")]), vec![found("beta", "1.0.0"), found("gamma", "1.0.0")]);
        let mut app = market_app(&jobs, vec![(found("beta", "1.0.0"), LoadState::Loaded), (found("gamma", "1.0.0"), LoadState::Off)]);
        select(&mut app, Item::Plugin(0));

        // Asked first; anything but y keeps it.
        ch(&mut app, 'x');
        assert!(screen(&app).contains("Remove Plugin beta?"), "{}", screen(&app));
        // A plugin running now goes when Prestissimo restarts, and the box says how.
        let note = app.ask().expect("the question is open").note;
        assert!(note.ends_with("A plugin running now goes once Prestissimo restarts (quit it with q or from its icon, then open it again)."), "{note}");
        ch(&mut app, 'n');
        assert!(!screen(&app).contains("Remove Plugin beta?"));
        std::thread::sleep(Duration::from_millis(50));
        app.poll_inbox();
        assert!(!jobs.asked().iter().any(|c| c.starts_with("remove")));

        // y removes it. It ran here, so it goes at the next start.
        ch(&mut app, 'x');
        ch(&mut app, 'y');
        pump(&mut app, "the removal", |a| a.settings.plugins.working.is_empty() && jobs.asked().iter().any(|c| c == "remove beta"));
        pump(&mut app, "the row", |a| a.settings.plugins.entries.iter().any(|e| e.removed));
        assert!(line_with(&app, "Plugin beta").contains("Removed: it goes after a restart"));
        select(&mut app, Item::Plugin(0));
        ch(&mut app, 'x');
        assert_eq!(app.status.as_deref(), Some("Plugin beta is removed already: it goes once Prestissimo restarts (quit it with q or from its icon, then open it again)"));

        // One that was off goes at once.
        let gamma = app.settings.plugins.entries.iter().position(|e| e.key == "gamma").unwrap();
        select(&mut app, Item::Plugin(gamma));
        ch(&mut app, 'x');
        ch(&mut app, 'y');
        pump(&mut app, "the removal", |a| !a.settings.plugins.entries.iter().any(|e| e.key == "gamma"));
        assert_eq!(app.status.as_deref(), Some("Removed Plugin gamma."));
        assert!(!screen(&app).contains("Off · 1.0.0"), "its row is gone");
    }

    #[test]
    fn another_repositorys_plugin_with_the_same_id_is_never_offered_as_an_update() {
        // Beta is installed from someone's repository; the list's beta, newer, is grace's.
        let grace = IndexEntry { repository: "https://github.com/grace/beta".into(), ..listed("beta", "9.0.0") };
        let jobs = MarketJobs::new(list_of(vec![listed("alpha", "1.0.0"), grace]), vec![found("beta", "1.0.0")]);
        let mut app = market_app(&jobs, vec![(found("beta", "1.0.0"), LoadState::Loaded)]);
        ch(&mut app, ',');
        pump(&mut app, "the list kept", |a| a.settings.plugins.index.is_some());
        select(&mut app, Item::Plugin(0));
        let row = line_with(&app, "Plugin beta");
        assert!(row.contains("On · 1.0.0 · someone") && !row.contains("update"), "{row}");
        ch(&mut app, 'u');
        assert_eq!(app.status.as_deref(), Some("The plugin list's beta is another plugin, from elsewhere, so it is no update for Plugin beta"));

        browse(&mut app);
        key(&mut app, KeyCode::Down);
        assert!(line_with(&app, "Plugin beta").contains("from another repository"), "{}", line_with(&app, "Plugin beta"));
        let refused = "Plugin beta is installed with the id beta, from another repository: it is not this plugin. i replaces it with the listed one (asked first).";
        ch(&mut app, 'u');
        assert!(screen(&app).contains(refused), "{}", screen(&app));
        // i asks first, in the one question box; Esc keeps what is installed.
        ch(&mut app, 'i');
        let text = screen(&app);
        let ask = app.ask().unwrap_or_else(|| panic!("{text}"));
        assert_eq!(ask.question, "Replace Plugin beta, from another repository, with the listed one?");
        assert!(ask.note.starts_with("Its settings stay.") && ask.note.ends_with("A plugin running now is replaced once Prestissimo restarts (quit it with q or from its icon, then open it again)."), "{ask:?}");
        assert!(text.contains("Replace a plugin"), "the box is drawn, titled: {text}");
        key(&mut app, KeyCode::Esc);
        assert!(app.settings.confirm.is_none() && app.market_open());
        // The details say it whole, in sentences, with no word cut.
        key(&mut app, KeyCode::Enter);
        let text = screen(&app);
        assert!(text.contains("Version 9.0.0. A plugin with the id beta was installed from another repository. i replaces it with this one (asked first)."), "{text}");
        assert!(!text.contains('…'), "{text}");
        std::thread::sleep(Duration::from_millis(50));
        app.poll_inbox();
        assert_eq!(jobs.asked(), ["plugin list, fetch false", "plugin list, fetch true"], "nothing installed or updated");
    }

    #[test]
    fn a_plugin_installed_by_hand_is_replaced_by_the_listed_one_after_y() {
        // Beta was copied in by hand (no source.toml); its manifest names another repository than the list's.
        let by_hand = Found { source: None, ..found("beta", "0.1.0") };
        let grace = IndexEntry { repository: "https://github.com/grace/beta".into(), ..listed("beta", "9.0.0") };
        let jobs = MarketJobs::new(list_of(vec![listed("alpha", "1.0.0"), grace]), vec![by_hand.clone()]);
        let mut app = market_app(&jobs, vec![(by_hand, LoadState::Loaded)]);
        browse(&mut app);
        key(&mut app, KeyCode::Down);
        assert!(line_with(&app, "Plugin beta").contains("installed by hand"), "{}", line_with(&app, "Plugin beta"));
        key(&mut app, KeyCode::Enter);
        let text = screen(&app);
        assert!(text.contains("A plugin with the id beta was installed by hand. i replaces it with this one (asked first)."), "{text}");
        // At 80 columns the sentence wraps, whole, with no word cut.
        app.resize(80, 30);
        let area = Rect::new(0, 0, 80, 30);
        let mut buf = Buffer::empty(area);
        crate::ui::draw(&mut buf, area, &app);
        let rows: Vec<String> = (0..30).map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect();
        let words: Vec<&str> = rows.iter().flat_map(|r| r.split_whitespace()).collect();
        let joined = words.join(" ");
        assert!(joined.contains("Version 9.0.0. A plugin with the id beta was installed by hand. i replaces it with this one (asked first)."), "{joined}");
        assert!(!joined.contains('…'), "{joined}");
        app.resize(W, H);
        ch(&mut app, 'i');
        let text = screen(&app);
        assert_eq!(app.ask().map(|a| a.question).as_deref(), Some("Replace Plugin beta, installed by hand, with the listed one?"), "{text}");
        // Esc keeps it.
        key(&mut app, KeyCode::Esc);
        assert!(jobs.asked().iter().all(|c| !c.starts_with("replace")), "{:?}", jobs.asked());
        ch(&mut app, 'i');
        ch(&mut app, 'y');
        pump(&mut app, "the replacement", |a| a.settings.plugins.working.is_empty() && jobs.asked().iter().any(|c| c == "replace beta"));
        assert!(screen(&app).contains("Replaced beta with Plugin beta 9.0.0."), "{}", screen(&app));
        // The folder now holds the listed version, from the list.
        let entry = app.settings.plugins.entries.iter().find(|e| e.key == "beta").unwrap();
        assert_eq!(entry.version, "9.0.0");
        assert!(entry.source.is_some());
    }

    /// The screen at `w` by `h`.
    fn screen_at(app: &TestApp, w: u16, h: u16) -> Vec<String> {
        let area = Rect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        crate::ui::draw(&mut buf, area, app);
        (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect()
    }

    #[test]
    fn a_plugins_about_text_wraps_whole_under_the_list_and_its_messages_are_sentences() {
        let described = Found { manifest: Ok(Manifest::parse("id = \"beta\"\nname = \"Plugin beta\"\nversion = \"1.0.0\"\napi = 1\nauthor = \"someone\"\ndescription = \"A made-up plugin that tells you what it plays and keeps the last few things it showed you in a list\"\nrepository = \"https://github.com/someone/beta\"\n").unwrap()), ..found("beta", "1.0.0") };
        let broken = found("gamma", "1.0.0");
        let jobs = MarketJobs::new(list_of(vec![listed("beta", "1.3.0")]), vec![described.clone(), broken.clone()]);
        let mut app = market_app(&jobs, vec![(described, LoadState::Loaded), (broken, LoadState::Failed("missing field `api` at line 3".into()))]);
        ch(&mut app, ',');
        pump(&mut app, "the list kept", |a| a.settings.plugins.index.is_some());
        app.resize(80, 30);
        select(&mut app, Item::Plugin(0));
        let lines = screen_at(&app, 80, 30);
        let text = lines.join("\n");
        // The row's own text is whole at 80 columns.
        assert!(text.contains("update 1.3.0 (u)"), "{text}");
        // The about text takes up to three lines and nothing is cut.
        let words = lines.iter().flat_map(|l| l.split_whitespace()).collect::<Vec<_>>().join(" ");
        assert!(words.contains("Version 1.3.0 is out. u updates it. A made-up plugin that tells you what it plays and keeps the last few things it showed you in a list. Enter turns it on or off after a restart; x removes it."), "{words}");
        assert!(!text.contains('…'), "{text}");
        let about_rows = lines.iter().filter(|l| ["Version 1.3.0 is out", "what it plays", "restart"].iter().any(|p| l.contains(p))).count();
        assert!((1..=3).contains(&about_rows), "{about_rows} rows:\n{text}");

        // A host's error text is a sentence, then the key.
        select(&mut app, Item::Plugin(1));
        let words = screen_at(&app, 80, 30).iter().flat_map(|l| l.split_whitespace().map(str::to_owned).collect::<Vec<_>>()).collect::<Vec<_>>().join(" ");
        assert!(words.contains("Missing field `api` at line 3. Enter turns it off."), "{words}");
    }

    #[test]
    fn a_plugin_whose_repository_was_renamed_is_offered_its_update() {
        // Beta came from the list, which gave GitHub's id for someone's repository.
        let beta = Found { source: Some(Source::List { repository: "https://github.com/someone/beta".into(), repo_id: Some(1001) }), ..found("beta", "1.0.0") };
        // The repository was renamed: the list has beta under its new address, with the same id.
        let renamed = IndexEntry { repository: "https://github.com/someone/beta-player".into(), repo_id: Some(1001), ..listed("beta", "2.0.0") };
        let jobs = MarketJobs::new(list_of(vec![listed("alpha", "1.0.0"), renamed]), vec![beta.clone()]);
        let mut app = market_app(&jobs, vec![(beta, LoadState::Loaded)]);
        ch(&mut app, ',');
        pump(&mut app, "the list kept", |a| a.settings.plugins.index.is_some());
        select(&mut app, Item::Plugin(0));
        let row = line_with(&app, "Plugin beta");
        assert!(row.contains("On · 1.0.0 · someone · update 2.0.0 (u)"), "{row}");

        browse(&mut app);
        key(&mut app, KeyCode::Down);
        let row = line_with(&app, "Plugin beta");
        assert!(row.contains("update 2.0.0") && !row.contains("another one installed"), "{row}");
        ch(&mut app, 'u');
        pump(&mut app, "the update", |a| a.settings.plugins.working.is_empty() && jobs.asked().iter().any(|c| c == "update beta"));
        assert!(screen(&app).contains("Updated Plugin beta from 1.0.0 to 2.0.0."), "{}", screen(&app));
    }

    #[test]
    fn the_remove_question_removes_the_plugin_it_named_after_the_list_moves() {
        let jobs = MarketJobs::new(list_of(vec![listed("alpha", "1.0.0")]), vec![found("beta", "1.0.0"), found("gamma", "1.0.0")]);
        let mut app = market_app(&jobs, vec![(found("beta", "1.0.0"), LoadState::Loaded), (found("gamma", "1.0.0"), LoadState::Off)]);
        select(&mut app, Item::Plugin(1));
        ch(&mut app, 'x');
        assert!(screen(&app).contains("Remove Plugin gamma?"), "{}", screen(&app));

        // An install finishes meanwhile: alpha comes first, and every row moves down one.
        jobs.folder.lock().unwrap().insert(0, found("alpha", "1.0.0"));
        let folder = jobs.folder.lock().unwrap().clone();
        app.plugin_changed("alpha".into(), Ok("Installed Plugin alpha 1.0.0.".into()), Some(folder));
        app.prepare();
        assert!(screen(&app).contains("Remove Plugin gamma?"), "the question still names gamma:\n{}", screen(&app));
        assert_eq!(app.settings.rows[app.settings.cursor.selected], PageRow::Item(Item::Plugin(2)), "the cursor stays on gamma");

        ch(&mut app, 'y');
        pump(&mut app, "the removal", |a| !a.settings.plugins.entries.iter().any(|e| e.key == "gamma"));
        assert!(jobs.asked().iter().any(|c| c == "remove gamma"));
        assert!(!jobs.asked().iter().any(|c| c == "remove beta"), "{:?}", jobs.asked());
        assert!(line_with(&app, "Plugin beta").contains("On · 1.0.0"));
    }

    #[test]
    fn a_plugin_that_could_not_be_changed_keeps_what_it_was() {
        let jobs = MarketJobs::new(list_of(vec![listed("beta", "2.0.0")]), vec![found("beta", "1.0.0")]);
        let mut app = market_app(&jobs, vec![(found("beta", "1.0.0"), LoadState::Loaded)]);
        *jobs.refuse.lock().unwrap() = Some("The plugin's manifest could not be fetched (no network, or the server's name cannot be found).".into());
        ch(&mut app, ',');
        pump(&mut app, "the list kept", |a| a.settings.plugins.index.is_some());
        select(&mut app, Item::Plugin(0));
        ch(&mut app, 'u');
        pump(&mut app, "the update", |a| a.settings.plugins.working.is_empty() && jobs.asked().iter().any(|c| c == "update beta"));
        app.prepare();
        assert_eq!(app.settings.plugins.entries[0].state, LoadState::Loaded);
        let row = line_with(&app, "Plugin beta");
        assert!(row.contains("On · 1.0.0 · someone · update 2.0.0 (u)"), "{row}");
        assert!(!screen(&app).contains("Installed or updated here"));
        assert_eq!(app.status.as_deref(), Some("The plugin's manifest could not be fetched (no network, or the server's name cannot be found)."));
    }

    #[test]
    fn a_list_that_could_not_be_fetched_says_why_and_a_stale_one_says_when() {
        let jobs = MarketJobs::new(Err("The list of plugins could not be fetched (nothing answers there).".into()), Vec::new());
        let mut app = market_app(&jobs, Vec::new());
        browse(&mut app);
        assert!(screen(&app).contains("The list of plugins could not be fetched (nothing answers there)."), "{}", screen(&app));
        key(&mut app, KeyCode::Esc);
        assert!(app.settings.plugins.market.is_none());

        let two_days = SystemTime::now() - Duration::from_secs(2 * 86_400 + 60);
        *jobs.list.lock().unwrap() = Ok(Fetched { index: Index { version: 1, generated: String::new(), plugins: vec![listed("alpha", "1.0.0"), listed("beta", "1.0.0")] }, at: two_days, stale: true });
        browse(&mut app);
        let text = screen(&app);
        assert!(text.contains("2 plugins, from the list fetched 2 days ago: it could not be fetched now"), "{text}");
        assert!(text.contains("Plugin alpha"));
    }

    #[test]
    fn every_key_but_ctrl_and_alt_ones_stays_with_the_marketplace() {
        let mut jobs = MarketJobs::new(list_of(vec![listed("alpha", "1.0.0"), listed("beta", "2.0.0")]), Vec::new());
        jobs.slow = Duration::from_millis(400);
        let mut app = market_app(&jobs, Vec::new());
        ch(&mut app, ',');
        pump(&mut app, "the list kept", |a| a.settings.plugins.index.is_some());
        select(&mut app, Item::BrowsePlugins);
        let under = app.settings.cursor.selected;

        // While the list is fetched, Enter and the keys of the Settings row under it do nothing:
        // the list is not asked for again, and Settings stays open.
        key(&mut app, KeyCode::Enter);
        for code in [KeyCode::Enter, KeyCode::Char(' '), KeyCode::Left, KeyCode::Right, KeyCode::Char('h')] {
            key(&mut app, code);
            assert!(app.market_open(), "{code:?} left the marketplace");
            assert_eq!(app.settings.plugins.asked, [true], "{code:?} asked for the list again");
            assert!(screen(&app).contains("Fetching the list of plugins..."), "{code:?}:\n{}", screen(&app));
        }
        pump(&mut app, "the list", |a| a.settings.plugins.market.as_ref().is_some_and(|m| m.fetched.is_some()));

        // On the list, with the cursor on Beta: Space, Left, Right and h, and the player's and
        // Settings' plain keys, leave the marketplace open and its cursor where it was.
        key(&mut app, KeyCode::Down);
        let keys = [KeyCode::Char(' '), KeyCode::Left, KeyCode::Right, KeyCode::Char('h'), KeyCode::Char('q'), KeyCode::Char(','), KeyCode::Char('?'), KeyCode::Char('1'), KeyCode::Tab, KeyCode::Delete];
        for code in keys {
            key(&mut app, code);
            assert!(app.market_open(), "{code:?} left the marketplace");
            assert_eq!(app.settings.plugins.market.as_ref().unwrap().view.selected_row(), Some("beta"), "{code:?} moved the cursor, or opened the marketplace again");
            assert!(app.settings.keys.is_none() && !app.should_quit(), "{code:?}");
        }
        // The same keys held with Ctrl or Alt stay here too: Ctrl+Backspace deletes a word in a
        // search box elsewhere, and must not close Settings.
        let held = [
            (KeyCode::Enter, KeyModifiers::CONTROL),
            (KeyCode::Left, KeyModifiers::CONTROL),
            (KeyCode::Right, KeyModifiers::CONTROL),
            (KeyCode::Backspace, KeyModifiers::CONTROL),
            (KeyCode::PageDown, KeyModifiers::CONTROL),
            (KeyCode::Left, KeyModifiers::ALT),
            (KeyCode::Right, KeyModifiers::ALT),
            (KeyCode::Esc, KeyModifiers::CONTROL),
        ];
        for (code, held) in held {
            app.handle_key(KeyEvent::new(code, held));
            assert!(app.market_open() && app.settings_open(), "{held:?}+{code:?} left the marketplace or Settings");
            assert_eq!(app.settings.cursor.selected, under, "{held:?}+{code:?} moved Settings' cursor");
        }
        std::thread::sleep(Duration::from_millis(50));
        app.poll_inbox();
        assert_eq!(jobs.asked(), ["plugin list, fetch false", "plugin list, fetch true"], "the list was asked for once");
        assert_eq!(app.settings.cursor.selected, under, "Settings' cursor did not move");

        // Esc goes back to Settings. Settings' own Ctrl or Alt character keys still reach it: Alt+,
        // closes it.
        key(&mut app, KeyCode::Esc);
        assert!(!app.market_open() && app.settings_open());
        key(&mut app, KeyCode::Enter);
        assert!(app.market_open());
        app.handle_key(KeyEvent::new(KeyCode::Char(','), KeyModifiers::ALT));
        assert!(!app.settings_open() && !app.market_open());
    }

    #[test]
    fn a_marketplace_of_2000_plugins_searches_within_a_frame() {
        let plugins: Vec<IndexEntry> = (0..2000).map(|i| IndexEntry { description: format!("Plugin number {i}, which does something useful with what plays"), ..listed(&format!("plugin-{i:04}"), "1.0.0") }).collect();
        let jobs = MarketJobs::new(list_of(plugins), Vec::new());
        let mut app = market_app(&jobs, Vec::new());
        browse(&mut app);
        assert!(screen(&app).contains("2,000 plugins"));
        let _budget = crate::budget_lock();

        let typed: Vec<char> = "plugin-1 useful 19".chars().collect();
        let mut worst = Duration::ZERO;
        let mut total = Duration::ZERO;
        let area = Rect::new(0, 0, W, H);
        let mut buf = Buffer::empty(area);
        for k in 0..200 {
            let code = match k {
                0 => KeyCode::Char('/'),
                _ if k % 9 == 8 => KeyCode::Backspace,
                _ if k % 23 == 22 => KeyCode::Down,
                _ => KeyCode::Char(typed[k % typed.len()]),
            };
            let started = Instant::now();
            key(&mut app, code);
            buf.reset();
            crate::ui::draw(&mut buf, area, &app);
            let took = started.elapsed();
            worst = worst.max(took);
            total += took;
        }
        println!("2,000 plugins, 200 keys each drawn at {W} by {H}: worst {:.2} ms, mean {:.3} ms", worst.as_secs_f64() * 1000.0, total.as_secs_f64() * 1000.0 / 200.0);
        assert!(app.settings.plugins.market.as_ref().unwrap().view.query().is_some(), "the keys went to the search box");
        assert!(worst < Duration::from_millis(16), "the worst key and frame took {worst:?}, over the 16 ms budget");
    }
}
