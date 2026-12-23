//! Building blocks: the screens a DLL plugin publishes (see prestissimo_plugin), held and driven
//! by the player on its own thread.
//!
//! A plugin publishes a whole [`Screen`] (a list, a page, a form or text, with a header and
//! single-key actions), and the player does the rest: the cursor, scrolling, typing into fields,
//! searching a list as the user types, and the yes or no question the plugin asked. The plugin
//! hears only what matters ([`KeyOutcome::Send`]): Enter on a row, an action key, a submitted
//! form, a remote search query, going back and the answer to its question.
//!
//! Keys:
//!
//! - Up, Down, PageUp, PageDown, Home and End move the cursor (and `j`, `k`, `g` and `G` unless
//!   the screen has an action on them). The cursor steps over section headings.
//! - Tabs ([`Screen::tabs`]) are drawn in a row at the top: a tab's key sends
//!   `Event::Action { key, row: None }` (not in a form, nor while a search box is open).
//! - Shelves of cards move as Apple Music's pages do: Up and Down between shelves, Left and Right
//!   within one, PageUp, PageDown, Home and End between shelves, Enter sends [`Event::Card`], and
//!   an action on a row is sent with the id of the card under the cursor.
//! - A list with columns is a table: a header row, and each row's cells aligned under it.
//! - `/` opens the search box of a list that searches. A local search keeps the rows in which
//!   every word of the query appears, case and accents aside (folded as the library folds). A
//!   remote one sends each change of the query, and the plugin publishes the results in a list
//!   with the same id. The box stays open only on a list of that id: a screen whose list has
//!   another id closes it, as a row's page opening should.
//! - Esc closes the search box, with the cursor kept on its row. Otherwise, on a screen that says
//!   where going back leads ([`Screen::back`]), Esc goes back, and so does Backspace outside a
//!   form; without one, both are the player's. Enter on a row sends it.
//! - Going back returns to what was left: when the screen that comes after a back has the id of
//!   a list or shelves the view left before (the last 16 are kept), its cursor row, scroll and
//!   local search are as they were, and the shelves' card and scroll too. A key on a tab or
//!   Enter on a row is no going back: there the plugin's cursor wins. A remote search's query is
//!   not kept: the plugin's screen holds the plain list.
//! - An action's key sends it, with the row under the cursor when the action is on a row.
//! - In a form, typing goes into the focused field; Tab and Down go to the next field, Shift+Tab
//!   and Up to the one before; Enter sends every field's value. A secret field's value is dropped
//!   from the screen once sent, and the next screen with the form brings back the plugin's value
//!   for it (as dots), unless something new was typed there meanwhile.
//! - With a question open, the player's one question key (`question::verdict`) has decided
//!   already and sends `y` for yes or Esc for no; this view only turns that into the answer.
//! - Ctrl or Alt alone are the player's (Alt+0 moves to the next mode); both together are AltGr
//!   typing a plain character.
//!
//! A child module of crate::app (declared there), like plugins.rs. [`super::blocks_ui`] draws it,
//! touching only the rows on screen.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use prestissimo_library::fold;
use prestissimo_plugin::{Body, Event, List, Screen, Search, Shelves};
use std::cell::Cell;

#[cfg(test)]
#[path = "blocks_tests.rs"]
mod tests;

/// Rows PageUp and PageDown move before the list has been drawn once.
const PAGE: usize = 20;
/// The longest value a form field takes, in characters.
const FIELD_MAX: usize = 512;
/// The longest search query, in characters.
const QUERY_MAX: usize = 200;
/// The widest mark column, in cells.
const MARK_MAX: u16 = 8;
/// How many screens' places a view keeps for going back.
const KEPT_MAX: usize = 16;

/// The shelves as they were: their id, the shelf the cursor was on, and in each shelf (by its id)
/// the card.
type ShelvesSnapshot = (String, Option<String>, Vec<(String, Option<String>)>);

/// What a view keeps of a list or shelves it left, for going back.
enum Kept {
    List { id: String, row: Option<String>, query: Option<String>, top: usize },
    Shelves { snapshot: ShelvesSnapshot, top: usize, lefts: Vec<usize> },
}

impl Kept {
    fn is(&self, shelves: bool, id: &str) -> bool {
        match self {
            Kept::List { id: kept, .. } => !shelves && kept == id,
            Kept::Shelves { snapshot, .. } => shelves && snapshot.0 == id,
        }
    }
}

/// What a screen is a place of: shelves (true) or a list, and its id.
fn place_of(screen: &Screen) -> Option<(bool, &str)> {
    match &screen.body {
        Body::Shelves(s) => Some((true, s.id.as_str())),
        _ => list_of(screen).map(|l| (false, l.id.as_str())),
    }
}

/// What a key did.
#[derive(Clone, Debug, PartialEq)]
pub enum KeyOutcome {
    /// The view took it.
    Handled,
    /// The player's own keys apply: `q` quits, `0` moves to the next mode.
    Ignored,
    /// The view took it, and the plugin hears this.
    Send(Event),
}

/// A line of a list as shown: a section's heading, or a row, by their places in the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    Heading(usize),
    Row(usize, usize),
}

/// The list of the screen (a list, or a page's), as shown.
#[derive(Default)]
pub(super) struct ListState {
    /// The headings and rows shown, after a local search.
    pub(super) shown: Vec<Entry>,
    /// Into `shown`, always on a row when there is one. For a text body, the first line shown.
    pub(super) cursor: usize,
    /// The first entry (or line) drawn last time.
    pub(super) top: Cell<usize>,
    /// The rows the list had on screen last time, for PageUp and PageDown.
    pub(super) page: Cell<usize>,
    /// The search box's query, while it is open.
    pub(super) query: Option<String>,
    /// Each row's folded search text, per section; made by the first local search of a screen.
    folded: Option<Vec<Vec<String>>>,
    /// The mark column's width in cells; 0 when no row has a mark.
    pub(super) mark_width: u16,
    /// How many rows are shown, counted once as the query changed (never on a frame).
    pub(super) found: usize,
}

/// The cursor on a screen of shelves: the shelf and, in each shelf, the card.
#[derive(Default)]
pub(super) struct ShelvesState {
    id: Option<String>,
    /// The shelf the cursor is on.
    pub(super) sel: usize,
    /// In each shelf, the card the cursor is on.
    pub(super) item: Vec<usize>,
    /// In each shelf, its first card drawn last time.
    pub(super) left: Vec<Cell<usize>>,
    /// The first shelf drawn last time.
    pub(super) top: Cell<usize>,
    /// The shelves that fit on screen last time, for PageUp and PageDown.
    pub(super) fit: Cell<usize>,
    /// The rows of a card: 2, or 3 when some card has a progress or a detail line.
    pub(super) lines: u16,
}

/// The form of the screen, as typed into.
#[derive(Default)]
pub(super) struct FormState {
    id: Option<String>,
    /// Each field's value, in the form's order.
    pub(super) values: Vec<String>,
    /// Each field's id and value as the plugin last published them. None once a secret was sent
    /// and dropped from the screen: the next screen gives the field the plugin's value again.
    published: Vec<(String, Option<String>)>,
    /// The field typing goes into.
    pub(super) focus: usize,
}

/// A published screen, with the cursor, the search, the typing and the open question.
pub struct BlockView {
    pub(super) screen: Screen,
    pub(super) list: ListState,
    pub(super) shelves: ShelvesState,
    pub(super) form: FormState,
    /// The open question: its id and its text.
    pub(super) question: Option<(String, String)>,
    /// The title of the mode `0` moves to, for the hints.
    pub(super) next_mode: String,
    /// The places of the lists and shelves left, oldest first, for going back.
    left: Vec<Kept>,
    /// Esc or Backspace sent `Back` and no other screen has come since.
    going_back: bool,
    /// A search to send again for the plugin: a going back to a list with a remote search puts
    /// the query back in the box, and the plugin shows the results only when it hears it.
    resend: Option<Event>,
}

impl Default for BlockView {
    fn default() -> Self {
        BlockView::new()
    }
}

/// The list a screen has: its own, or its page's.
pub(super) fn list_of(screen: &Screen) -> Option<&List> {
    match &screen.body {
        Body::List(list) => Some(list),
        Body::Page(page) => Some(&page.list),
        Body::Form(_) | Body::Text(_) | Body::Shelves(_) => None,
    }
}

impl BlockView {
    /// An empty screen, until the plugin publishes one.
    pub fn new() -> BlockView {
        BlockView { screen: Screen::default(), list: ListState::default(), shelves: ShelvesState::default(), form: FormState::default(), question: None, next_mode: "Apple Music".into(), left: Vec::new(), going_back: false, resend: None }
    }

    /// The title of the mode `0` moves to, named in the hints. Apple Music until told otherwise;
    /// empty names none (a plugin's settings page, which is no mode).
    pub fn set_next_mode(&mut self, title: &str) {
        if self.next_mode != title {
            self.next_mode = title.to_owned();
        }
    }

    /// The screen as published.
    pub fn screen(&self) -> &Screen {
        &self.screen
    }

    /// The id of the row under the cursor.
    pub fn selected_row(&self) -> Option<&str> {
        if let Body::Shelves(shelves) = &self.screen.body {
            return self.selected_card(shelves).map(|(_, card)| card);
        }
        let list = list_of(&self.screen)?;
        match self.list.shown.get(self.list.cursor)? {
            Entry::Row(s, r) => Some(list.sections[*s].rows[*r].id.as_str()),
            Entry::Heading(_) => None,
        }
    }

    /// The ids of the shelf and the card under the cursor.
    fn selected_card<'a>(&self, shelves: &'a Shelves) -> Option<(&'a str, &'a str)> {
        let shelf = shelves.shelves.get(self.shelves.sel)?;
        let card = shelf.cards.get(*self.shelves.item.get(self.shelves.sel)?)?;
        Some((shelf.id.as_str(), card.id.as_str()))
    }

    /// The search box's query, while it is open.
    pub fn query(&self) -> Option<&str> {
        self.list.query.as_deref()
    }

    /// The open question's text.
    pub fn question(&self) -> Option<&str> {
        self.question.as_ref().map(|(_, text)| text.as_str())
    }

    /// Takes the plugin's new screen. The cursor stays on its row when the list is the same one
    /// and the row is still there; otherwise it goes to the list's own cursor, else the first
    /// row. A search stays open on the same list (a remote search's results come under the id
    /// it was sent with), and closes on another. A form keeps what was typed into it, except in
    /// a field whose value the plugin changed.
    pub fn set(&mut self, screen: Screen) {
        let restore = self.remember(&screen);
        let old_list = list_of(&self.screen).map(|l| l.id.clone());
        let old_row = self.selected_row().map(str::to_owned);
        let was_text = matches!(self.screen.body, Body::Text(_));
        let old_shelves = match &restore {
            Some(Kept::Shelves { snapshot, .. }) => Some(snapshot.clone()),
            _ => self.shelves_snapshot(),
        };
        self.screen = screen;
        if let Body::Shelves(new) = &self.screen.body {
            shelves_set(&mut self.shelves, new, old_shelves);
            if let Some(Kept::Shelves { top, lefts, .. }) = &restore {
                self.shelves.top.set(*top);
                if lefts.len() == self.shelves.left.len() {
                    self.shelves.left.iter().zip(lefts).for_each(|(cell, at)| cell.set(*at));
                }
            }
        } else {
            self.shelves = ShelvesState::default();
        }

        match list_of(&self.screen) {
            Some(list) => {
                let same = old_list.as_deref() == Some(list.id.as_str());
                let state = &mut self.list;
                if !same || list.search == Search::Off {
                    state.query = None;
                }
                let back_to = match &restore {
                    Some(Kept::List { row, query, top, .. }) => Some((row.as_deref(), query.as_deref(), *top)),
                    _ => None,
                };
                if let (Some((_, Some(query), _)), false) = (back_to, same) {
                    match list.search {
                        Search::Local => state.query = Some(query.to_owned()),
                        // The plugin keeps its results for the query it was sent last, so the
                        // same query sent again changes nothing when it already shows them.
                        Search::Remote => {
                            state.query = Some(query.to_owned());
                            self.resend = Some(Event::Search { list: list.id.clone(), query: query.to_owned() });
                        }
                        Search::Off => {}
                    }
                }
                state.folded = None;
                // The mark column: as wide as the list says or its widest mark, and never narrower
                // while the screen keeps the list's id, so the rows' text never moves. A one-cell
                // mark has its own slot and takes no width.
                let seen = list.sections.iter().flat_map(|s| &s.rows).filter_map(|r| r.mark.as_deref()).map(|m| crate::look::width(m) as u16).max().unwrap_or(0);
                let kept = if same { state.mark_width } else { 0 };
                let wide = seen.max(list.mark_width.unwrap_or(0)).min(MARK_MAX).max(kept);
                state.mark_width = if wide <= 1 { 0 } else { wide };
                refilter(list, state);
                let kept = old_row.filter(|_| same).or_else(|| back_to.and_then(|(row, _, _)| row.map(str::to_owned))).and_then(|id| find(list, state, &id));
                state.cursor = kept.or_else(|| list.cursor.as_deref().and_then(|id| find(list, state, id))).unwrap_or_else(|| first_row(state));
                if !same {
                    state.top.set(back_to.map_or(0, |(_, _, top)| top));
                }
            }
            None => {
                let text = matches!(self.screen.body, Body::Text(_));
                if !(text && was_text) {
                    self.list = ListState::default();
                }
            }
        }

        if let Body::Form(form) = &self.screen.body {
            let state = &mut self.form;
            let same = state.id.as_deref() == Some(form.id.as_str());
            let focused = same.then(|| state.published.get(state.focus).map(|(id, _)| id.clone())).flatten();
            let mut values = Vec::with_capacity(form.fields.len());
            for field in &form.fields {
                let before = state.published.iter().position(|(id, _)| *id == field.id).filter(|_| same);
                let value = match before.map(|i| (&state.published[i].1, &state.values[i])) {
                    // Unchanged by the plugin: what was typed stays.
                    Some((Some(published), typed)) if *published == field.value => typed.clone(),
                    // A secret sent and dropped: what was typed since, or else the plugin's value.
                    Some((None, typed)) if !typed.is_empty() => typed.clone(),
                    // The plugin changed it, or it is new: the plugin's value.
                    _ => field.value.clone(),
                };
                values.push(value);
            }
            state.values = values;
            state.published = form.fields.iter().map(|f| (f.id.clone(), Some(f.value.clone()))).collect();
            // The same form again keeps its focus; one that was not on screen starts on its first
            // empty field (the password after "Sign in again."), or the first.
            let first_empty = state.values.iter().position(String::is_empty).unwrap_or(0);
            state.focus = if same { focused.and_then(|id| form.fields.iter().position(|f| f.id == id)).unwrap_or(first_empty) } else { first_empty };
            state.id = Some(form.id.clone());
        } else {
            self.form = FormState::default();
        }
    }

    /// The snapshot of the shelves on screen: what [`shelves_set`] needs to put the cursor back.
    fn shelves_snapshot(&self) -> Option<ShelvesSnapshot> {
        let Body::Shelves(old) = &self.screen.body else { return None };
        let cards = old.shelves.iter().enumerate().map(|(i, s)| (s.id.clone(), self.shelves.item.get(i).and_then(|&c| s.cards.get(c)).map(|c| c.id.clone()))).collect();
        Some((old.id.clone(), self.selected_card(old).map(|(s, _)| s.to_owned()), cards))
    }

    /// Before `next` replaces the screen: keeps the place of the list or shelves it leaves, or,
    /// after a going back, hands back what was kept of the one it returns to. Nothing happens
    /// while the same list or shelves are published again.
    fn remember(&mut self, next: &Screen) -> Option<Kept> {
        let (now, then) = (place_of(&self.screen), place_of(next));
        if now == then {
            return None;
        }
        // Any other place is the end of a going back, kept or not.
        if std::mem::take(&mut self.going_back) {
            let at = then.and_then(|(shelves, id)| self.left.iter().position(|k| k.is(shelves, id)))?;
            self.left.truncate(at + 1);
            return self.left.pop();
        }
        let (shelves, id) = now?;
        let kept = if shelves {
            Kept::Shelves { snapshot: self.shelves_snapshot()?, top: self.shelves.top.get(), lefts: self.shelves.left.iter().map(Cell::get).collect() }
        } else {
            let list = list_of(&self.screen)?;
            let query = self.list.query.clone().filter(|_| list.search != Search::Off);
            Kept::List { id: list.id.clone(), row: self.selected_row().map(str::to_owned), query, top: self.list.top.get() }
        };
        self.left.retain(|k| !k.is(shelves, id));
        self.left.push(kept);
        if self.left.len() > KEPT_MAX {
            self.left.remove(0);
        }
        None
    }

    /// The search to send the plugin again after the last screen (see `resend`), once.
    pub fn take_resend(&mut self) -> Option<Event> {
        self.resend.take()
    }

    /// A yes or no question, drawn as the one question box; the next key answers it.
    pub fn ask(&mut self, id: String, question: String) {
        self.question = Some((id, question));
    }

    /// Drops the open question, unanswered.
    pub fn clear(&mut self) {
        self.question = None;
    }

    /// A key, on the player's thread. See the module's documentation for the keys.
    pub fn key(&mut self, key: KeyEvent) -> KeyOutcome {
        if key.kind == KeyEventKind::Release {
            return KeyOutcome::Handled;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl != alt {
            return KeyOutcome::Ignored;
        }
        let repeat = key.kind == KeyEventKind::Repeat;
        if self.question.is_some() {
            // Which keys answer, and how a held key or a Ctrl key is treated, is the one rule in
            // `question::verdict`: the key here is its reply, `y` or Esc.
            let (id, _) = self.question.take().unwrap_or_default();
            return KeyOutcome::Send(Event::Answer { id, yes: key.code == KeyCode::Char('y') });
        }
        if let Some(outcome) = self.tab_key(key.code, repeat) {
            return outcome;
        }
        match self.screen.body {
            Body::Shelves(_) => self.shelves_key(key.code, repeat),
            Body::Form(_) => self.form_key(key.code, repeat),
            Body::Text(_) => self.text_key(key.code, repeat),
            Body::List(_) | Body::Page(_) if self.list.query.is_some() => self.search_key(key.code, repeat),
            Body::List(_) | Body::Page(_) => self.list_key(key.code, repeat),
        }
    }

    /// A tab's key: sent as an action with no row, except in a form and while a search box is open.
    fn tab_key(&self, code: KeyCode, repeat: bool) -> Option<KeyOutcome> {
        let KeyCode::Char(c) = code else { return None };
        if matches!(self.screen.body, Body::Form(_)) || self.list.query.is_some() || !self.screen.tabs.iter().any(|t| t.key == c) {
            return None;
        }
        Some(if repeat { KeyOutcome::Handled } else { KeyOutcome::Send(Event::Action { key: c, row: None }) })
    }

    /// The action on `c`, sent with the row under the cursor when it is on a row.
    fn action(&self, c: char, repeat: bool) -> Option<KeyOutcome> {
        let action = self.screen.actions.iter().find(|a| a.key == c)?;
        if repeat {
            return Some(KeyOutcome::Handled);
        }
        let row = if action.on_row { self.selected_row().map(str::to_owned) } else { None };
        // An action on a row has nothing to act on with no row or card under the cursor.
        if action.on_row && row.is_none() {
            return Some(KeyOutcome::Handled);
        }
        Some(KeyOutcome::Send(Event::Action { key: c, row }))
    }

    fn page(&self) -> usize {
        match self.list.page.get() {
            0 => PAGE,
            n => n,
        }
    }

    /// Esc or Backspace: back, when the screen says where to.
    fn back(&mut self, repeat: bool) -> KeyOutcome {
        match &self.screen.back {
            None => KeyOutcome::Ignored,
            Some(_) if repeat => KeyOutcome::Handled,
            Some(_) => {
                self.going_back = true;
                KeyOutcome::Send(Event::Back)
            }
        }
    }

    /// Enter: the row under the cursor.
    fn enter(&self, repeat: bool) -> KeyOutcome {
        match (list_of(&self.screen), self.selected_row()) {
            (Some(list), Some(row)) if !repeat => KeyOutcome::Send(Event::Row { list: list.id.clone(), row: row.to_owned() }),
            _ => KeyOutcome::Handled,
        }
    }

    /// Keys on shelves: Up and Down between shelves, Left and Right within one, as Apple Music's
    /// pages.
    fn shelves_key(&mut self, code: KeyCode, repeat: bool) -> KeyOutcome {
        let Body::Shelves(shelves) = &self.screen.body else { return KeyOutcome::Ignored };
        match code {
            KeyCode::Enter => {
                return match (self.selected_card(shelves), repeat) {
                    (Some((shelf, card)), false) => KeyOutcome::Send(Event::Card { shelves: shelves.id.clone(), shelf: shelf.to_owned(), card: card.to_owned() }),
                    _ => KeyOutcome::Handled,
                };
            }
            KeyCode::Esc | KeyCode::Backspace => return self.back(repeat),
            KeyCode::Char(c) => {
                if let Some(outcome) = self.action(c, repeat) {
                    return outcome;
                }
            }
            _ => {}
        }
        let state = &mut self.shelves;
        let has = |i: usize| shelves.shelves.get(i).is_some_and(|s| !s.cards.is_empty());
        let last = shelves.shelves.len().saturating_sub(1);
        // The nearest shelf with cards from `from` in the direction of `by`, else none.
        let toward = |from: usize, by: isize| -> Option<usize> {
            let mut i = from as isize + by;
            while i >= 0 && i as usize <= last {
                if has(i as usize) {
                    return Some(i as usize);
                }
                i += by.signum();
            }
            None
        };
        let page = state.fit.get().max(1) as isize;
        match code {
            KeyCode::Up | KeyCode::Char('k') => state.sel = toward(state.sel, -1).unwrap_or(state.sel),
            KeyCode::Down | KeyCode::Char('j') => state.sel = toward(state.sel, 1).unwrap_or(state.sel),
            KeyCode::PageUp => state.sel = toward(state.sel, -page).or_else(|| (0..=last).find(|&i| has(i))).unwrap_or(state.sel),
            KeyCode::PageDown => state.sel = toward(state.sel, page).or_else(|| (0..=last).rev().find(|&i| has(i))).unwrap_or(state.sel),
            KeyCode::Home => state.sel = (0..=last).find(|&i| has(i)).unwrap_or(state.sel),
            KeyCode::End => state.sel = (0..=last).rev().find(|&i| has(i)).unwrap_or(state.sel),
            KeyCode::Left | KeyCode::Right => {
                let n = shelves.shelves.get(state.sel).map_or(0, |s| s.cards.len());
                if let (Some(item), true) = (state.item.get_mut(state.sel), n > 0) {
                    *item = if code == KeyCode::Left { item.saturating_sub(1) } else { (*item + 1).min(n - 1) };
                }
            }
            _ => return KeyOutcome::Ignored,
        }
        KeyOutcome::Handled
    }

    fn list_key(&mut self, code: KeyCode, repeat: bool) -> KeyOutcome {
        let page = self.page() as isize;
        match code {
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.step(-page),
            KeyCode::PageDown => self.step(page),
            KeyCode::Home => self.list.cursor = first_row(&self.list),
            KeyCode::End => self.list.cursor = last_row(&self.list),
            KeyCode::Enter => return self.enter(repeat),
            KeyCode::Esc | KeyCode::Backspace => return self.back(repeat),
            KeyCode::Char(c) => {
                if let Some(outcome) = self.action(c, repeat) {
                    return outcome;
                }
                match c {
                    '/' if list_of(&self.screen).is_some_and(|l| l.search != Search::Off) => {
                        self.list.query = Some(String::new());
                    }
                    'k' => self.step(-1),
                    'j' => self.step(1),
                    'g' => self.list.cursor = first_row(&self.list),
                    'G' => self.list.cursor = last_row(&self.list),
                    _ => return KeyOutcome::Ignored,
                }
            }
            _ => return KeyOutcome::Ignored,
        }
        KeyOutcome::Handled
    }

    fn search_key(&mut self, code: KeyCode, repeat: bool) -> KeyOutcome {
        let page = self.page() as isize;
        let Some(query) = self.list.query.as_mut() else { return KeyOutcome::Ignored };
        match code {
            KeyCode::Esc => {
                let had = !query.is_empty();
                self.list.query = None;
                return self.search_closed(had);
            }
            KeyCode::Enter => return self.enter(repeat),
            KeyCode::Backspace => {
                if query.pop().is_none() {
                    return KeyOutcome::Handled;
                }
            }
            KeyCode::Char(c) if !c.is_control() => {
                if query.chars().count() >= QUERY_MAX {
                    return KeyOutcome::Handled;
                }
                query.push(c);
            }
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.step(-page),
            KeyCode::PageDown => self.step(page),
            KeyCode::Home => self.list.cursor = first_row(&self.list),
            KeyCode::End => self.list.cursor = last_row(&self.list),
            _ => {}
        }
        match code {
            KeyCode::Backspace | KeyCode::Char(_) => self.query_changed(true),
            _ => KeyOutcome::Handled,
        }
    }

    /// After the query changed (`changed`): a local search filters the rows again, from the
    /// first match; a remote one sends the query.
    fn query_changed(&mut self, changed: bool) -> KeyOutcome {
        let Some(list) = list_of(&self.screen) else { return KeyOutcome::Handled };
        if list.search == Search::Remote {
            if !changed {
                return KeyOutcome::Handled;
            }
            return KeyOutcome::Send(Event::Search { list: list.id.clone(), query: self.list.query.clone().unwrap_or_default() });
        }
        refilter(list, &mut self.list);
        self.list.cursor = first_row(&self.list);
        self.list.top.set(0);
        KeyOutcome::Handled
    }

    /// The search box closed, with a query in it when `had`. A local search shows every row
    /// again, with the cursor still on the row it was on (so an action on a row found acts on
    /// that row); a remote one sends the empty query.
    fn search_closed(&mut self, had: bool) -> KeyOutcome {
        let Some(list) = list_of(&self.screen) else { return KeyOutcome::Handled };
        if list.search == Search::Remote {
            return self.query_changed(had);
        }
        let row = self.selected_row().map(str::to_owned);
        refilter(list, &mut self.list);
        self.list.cursor = row.and_then(|id| find(list, &self.list, &id)).unwrap_or_else(|| first_row(&self.list));
        KeyOutcome::Handled
    }

    /// Moves the cursor `by` rows (headings are stepped over), within the list.
    fn step(&mut self, by: isize) {
        let shown = &self.list.shown;
        let len = shown.len();
        if len == 0 {
            return;
        }
        let to = (self.list.cursor as isize + by).clamp(0, len as isize - 1) as usize;
        let is_row = |i: &usize| matches!(shown[*i], Entry::Row(..));
        let ahead = || (to..len).find(is_row);
        let behind = || (0..=to).rev().find(is_row);
        let found = if by >= 0 { ahead().or_else(behind) } else { behind().or_else(ahead) };
        if let Some(i) = found {
            self.list.cursor = i;
        }
    }

    fn form_key(&mut self, code: KeyCode, repeat: bool) -> KeyOutcome {
        let Body::Form(form) = &self.screen.body else { return KeyOutcome::Ignored };
        let state = &mut self.form;
        let fields = form.fields.len();
        // While the plugin works the form is still: only Esc and the harness's keys act.
        if form.busy && code != KeyCode::Esc {
            return KeyOutcome::Handled;
        }
        match code {
            KeyCode::Esc => return self.back(repeat),
            KeyCode::Tab | KeyCode::Down if fields > 0 => state.focus = (state.focus + 1) % fields,
            KeyCode::BackTab | KeyCode::Up if fields > 0 => state.focus = (state.focus + fields - 1) % fields,
            KeyCode::Backspace => {
                if let Some(value) = state.values.get_mut(state.focus) {
                    value.pop();
                }
            }
            KeyCode::Enter if repeat || form.busy => {}
            KeyCode::Enter => {
                let values = form.fields.iter().zip(&state.values).map(|(f, v)| (f.id.clone(), v.clone())).collect();
                // A secret is not kept on screen once sent. The plugin's next screen with this form
                // gives it the plugin's value again, so a value the plugin filled in is not lost.
                for ((field, value), published) in form.fields.iter().zip(state.values.iter_mut()).zip(state.published.iter_mut()) {
                    if field.secret {
                        value.clear();
                        published.1 = None;
                    }
                }
                return KeyOutcome::Send(Event::Form { form: form.id.clone(), values });
            }
            KeyCode::Char(c) if !c.is_control() => {
                if let Some(value) = state.values.get_mut(state.focus) {
                    if value.chars().count() < FIELD_MAX {
                        value.push(c);
                    }
                }
            }
            _ => {}
        }
        KeyOutcome::Handled
    }

    fn text_key(&mut self, code: KeyCode, repeat: bool) -> KeyOutcome {
        let Body::Text(lines) = &self.screen.body else { return KeyOutcome::Ignored };
        let page = self.page();
        let last = lines.len().saturating_sub(page);
        let top = &mut self.list.cursor;
        match code {
            KeyCode::Up => *top = top.saturating_sub(1),
            KeyCode::Down => *top = (*top + 1).min(last),
            KeyCode::PageUp => *top = top.saturating_sub(page),
            KeyCode::PageDown => *top = (*top + page).min(last),
            KeyCode::Home => *top = 0,
            KeyCode::End => *top = last,
            KeyCode::Esc | KeyCode::Backspace => return self.back(repeat),
            KeyCode::Char(c) => {
                if let Some(outcome) = self.action(c, repeat) {
                    return outcome;
                }
                let top = &mut self.list.cursor;
                match c {
                    'k' => *top = top.saturating_sub(1),
                    'j' => *top = (*top + 1).min(last),
                    'g' => *top = 0,
                    'G' => *top = last,
                    _ => return KeyOutcome::Ignored,
                }
            }
            _ => return KeyOutcome::Ignored,
        }
        KeyOutcome::Handled
    }
}

/// Lists the entries to show: every heading and row, or with a local search's query, the rows
/// in which every word of it appears (under their headings).
fn refilter(list: &List, state: &mut ListState) {
    refilter_entries(list, state);
    state.found = state.shown.iter().filter(|e| matches!(e, Entry::Row(..))).count();
}

fn refilter_entries(list: &List, state: &mut ListState) {
    state.shown.clear();
    let words: Vec<String> = match (&state.query, list.search) {
        (Some(query), Search::Local) => fold(query).split_whitespace().map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    if words.is_empty() {
        for (s, section) in list.sections.iter().enumerate() {
            if section.title.is_some() {
                state.shown.push(Entry::Heading(s));
            }
            state.shown.extend((0..section.rows.len()).map(|r| Entry::Row(s, r)));
        }
        return;
    }
    let folded = state.folded.get_or_insert_with(|| list.sections.iter().map(|s| s.rows.iter().map(|r| fold(&searched(r))).collect()).collect());
    for (s, section) in list.sections.iter().enumerate() {
        let start = state.shown.len();
        if section.title.is_some() {
            state.shown.push(Entry::Heading(s));
        }
        let before = state.shown.len();
        state.shown.extend((0..section.rows.len()).filter(|&r| words.iter().all(|w| folded[s][r].contains(w.as_str()))).map(|r| Entry::Row(s, r)));
        if state.shown.len() == before {
            // No match in this section: no heading either.
            state.shown.truncate(start);
        }
    }
}

/// What a local search matches in a row: its `search` text, else the cells of a table row (so a
/// table row needs no search text), else its text.
fn searched(row: &prestissimo_plugin::Row) -> std::borrow::Cow<'_, str> {
    match (&row.search, row.cells.is_empty()) {
        (Some(search), _) => search.as_str().into(),
        (None, false) => row.cells.join(" ").into(),
        (None, true) => row.text.as_str().into(),
    }
}

/// The entry of the row with this id, among those shown.
fn find(list: &List, state: &ListState, id: &str) -> Option<usize> {
    state.shown.iter().position(|e| matches!(*e, Entry::Row(s, r) if list.sections[s].rows[r].id == id))
}

fn first_row(state: &ListState) -> usize {
    state.shown.iter().position(|e| matches!(e, Entry::Row(..))).unwrap_or(0)
}

fn last_row(state: &ListState) -> usize {
    state.shown.iter().rposition(|e| matches!(e, Entry::Row(..))).unwrap_or(0)
}

/// The cursor after new shelves came: on the shelf and the cards it was on, when they are still
/// there, in the same shelves (the same id) only.
fn shelves_set(state: &mut ShelvesState, new: &Shelves, old: Option<(String, Option<String>, Vec<(String, Option<String>)>)>) {
    let same = old.as_ref().is_some_and(|(id, _, _)| *id == new.id);
    // The old shelves by id, once, so each new shelf finds its old card in one step (the first
    // shelf with an id wins, as it always did).
    let mut cards: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    if same {
        for (id, card) in old.iter().flat_map(|(_, _, shelves)| shelves) {
            cards.entry(id.as_str()).or_insert_with(|| card.as_deref().unwrap_or(""));
        }
    }
    let kept = |shelf: &prestissimo_plugin::Shelf| -> usize {
        match cards.get(shelf.id.as_str()) {
            Some(card) if !card.is_empty() => shelf.cards.iter().position(|c| c.id == *card).unwrap_or(0),
            _ => 0,
        }
    };
    state.item = new.shelves.iter().map(kept).collect();
    let on = old.as_ref().filter(|_| same).and_then(|(_, shelf, _)| shelf.as_ref()).and_then(|id| new.shelves.iter().position(|s| s.id == *id && !s.cards.is_empty()));
    state.sel = on.or_else(|| new.shelves.iter().position(|s| !s.cards.is_empty())).unwrap_or(0);
    let rows = if new.shelves.iter().flat_map(|s| &s.cards).any(|c| c.progress.is_some() || c.detail.is_some()) { 3 } else { 2 };
    state.lines = rows;
    if !same || state.left.len() != new.shelves.len() {
        state.left = new.shelves.iter().map(|_| Cell::new(0)).collect();
    }
    if !same {
        state.top.set(0);
    }
    state.id = Some(new.id.clone());
}
