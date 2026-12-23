//! Drawing for the actions menu ([`crate::actions`]): the menu, the playlist picker, the new
//! playlist's name, the delete confirmation and the credits, each a box over the screen; and the
//! heart on Favourite songs, in song rows and the now-playing bar.
//!
//! A child module of `ui`, so it draws with the same helpers. Only the rows a box shows are
//! touched (a long credits list or playlist picker draws one screenful).

use super::{hline, put, width, ACCENT, DIM, MUTED, SELECTED_BG, WARN};
use crate::look::panel;
use crate::actions::{self, CreditsState, Mode, Target};
use crate::app::App;
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use prestissimo_apple::browse::Rating;
use prestissimo_apple::Song;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

/// The mark of a Favourite song.
pub const HEART: &str = "♥";
/// The widest box.
const MAX_W: u16 = 60;
/// The narrowest box (when the screen allows).
const MIN_W: u16 = 30;

thread_local! {
    /// The ratings known while a frame is drawn (lent by [`Hearts`]); None between frames.
    static RATINGS: RefCell<Option<Arc<HashMap<String, Rating>>>> = const { RefCell::new(None) };
}

/// Lends the app's ratings to the row drawing for one frame (rows are drawn without the app):
/// [`loved`] reads them until this is dropped. They are shared, never copied.
pub(super) struct Hearts;

impl Hearts {
    pub(super) fn lend<C: Catalog, E: EngineLink>(app: &App<C, E>) -> Hearts {
        RATINGS.with(|r| *r.borrow_mut() = Some(app.ratings()));
        Hearts
    }
}

impl Drop for Hearts {
    fn drop(&mut self) {
        RATINGS.with(|r| *r.borrow_mut() = None);
    }
}

/// Whether a song is a Favourite, as far as the frame being drawn knows.
pub(super) fn loved(song: &Song) -> bool {
    let Some(key) = actions::song_key(song) else { return false };
    RATINGS.with(|r| r.borrow().as_ref().is_some_and(|m| m.get(key) == Some(&Rating::Love)))
}

/// Draws the open menu or dialog over the screen. None when none is open; otherwise where the
/// text cursor goes (in the name input), if anywhere.
pub(super) fn overlay<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>) -> Option<Option<Position>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let muted = Style::new().fg(MUTED);
    match app.actions_mode() {
        Mode::Closed => None,
        Mode::Menu(m) => {
            let detail = target_detail(&m.target);
            let head = [(actions::item_name(&m.target.item), bold), (detail.as_str(), muted)];
            let rows: Vec<&str> = m.choices.iter().map(|c| c.label()).collect();
            list_box(buf, area, actions::kind_name(&m.target.item), &head, &rows, m.selected);
            Some(None)
        }
        Mode::Picker(p) => {
            let head = [(actions::item_name(&p.target.item), bold), ("Add it to:", muted)];
            let mut rows: Vec<&str> = Vec::with_capacity(p.rows());
            rows.push("+ New Playlist");
            rows.extend(p.playlists.iter().map(|pl| pl.name.as_str()));
            list_box(buf, area, "Add to Playlist", &head, &rows, p.selected);
            Some(None)
        }
        Mode::Naming(n) => Some(naming(buf, area, &n.target, &n.text)),
        // The delete question is the harness's one question box, drawn by `ui`.
        Mode::Confirm(_) => Some(None),
        Mode::Credits(c) => {
            credits(buf, area, c, app.rows());
            Some(None)
        }
    }
}

/// "Song · Artist", "Now playing · Artist", "Playlist".
fn target_detail(t: &Target) -> String {
    let kind = if t.now_playing { "Now playing" } else { actions::kind_name(&t.item) };
    match actions::item_detail(&t.item) {
        "" => kind.to_string(),
        detail => format!("{kind} · {detail}"),
    }
}

/// How wide a box for these lines is: the widest line plus room for the border and a marker,
/// between [`MIN_W`] and [`MAX_W`] (and never wider than `area`).
fn box_width<'a>(area: Rect, lines: impl IntoIterator<Item = &'a str>) -> u16 {
    let widest = lines.into_iter().map(width).max().unwrap_or(0).min(MAX_W as usize) as u16;
    (widest + 6).clamp(MIN_W, MAX_W).min(area.width)
}

/// A box with `head` lines, a rule, then `rows` to choose from (the selected one highlighted and
/// scrolled into view). With no rows there is no rule.
fn list_box(buf: &mut Buffer, area: Rect, title: &str, head: &[(&str, Style)], rows: &[&str], selected: usize) {
    let rule = usize::from(!rows.is_empty());
    let lines = head.iter().map(|(s, _)| *s).chain(rows.iter().map(|s| *s)).chain([title]);
    let w = box_width(area, lines);
    let h = (2 + head.len() + rule + rows.len()).min(u16::MAX as usize) as u16;
    let inner = panel(buf, area, w, h, title);
    if inner.width == 0 {
        return;
    }
    let mut y = inner.y;
    for (text, style) in head {
        if y >= inner.bottom() {
            return;
        }
        put(buf, inner.x, y, text, inner.width, *style);
        y += 1;
    }
    if rows.is_empty() || y >= inner.bottom() {
        return;
    }
    hline(buf, inner.x - 1, y, inner.width + 2, "─", Style::new().fg(DIM));
    y += 1;
    let shown = inner.bottom().saturating_sub(y) as usize;
    if shown == 0 {
        return;
    }
    let top = if selected >= shown { selected + 1 - shown } else { 0 };
    for (i, label) in rows.iter().enumerate().skip(top).take(shown) {
        let line = Rect::new(inner.x - 1, y, inner.width + 2, 1);
        if i == selected {
            buf.set_style(line, Style::new().bg(SELECTED_BG));
            put(buf, inner.x, y, "›", 1, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
            put(buf, inner.x + 2, y, label, inner.width.saturating_sub(2), Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
        } else {
            put(buf, inner.x + 2, y, label, inner.width.saturating_sub(2), Style::new());
        }
        y += 1;
    }
}

/// The new playlist's name, on one line; returns where the text cursor goes.
fn naming(buf: &mut Buffer, area: Rect, target: &Target, text: &str) -> Option<Position> {
    let label = "Name: ";
    let for_what = format!("With {}", actions::item_name(&target.item));
    let w = box_width(area, [for_what.as_str(), "New Playlist"]).max(MIN_W.min(area.width));
    let inner = panel(buf, area, w.max(44.min(area.width)), 5, "New Playlist");
    if inner.width == 0 || inner.height < 3 {
        return None;
    }
    put(buf, inner.x, inner.y, &for_what, inner.width, Style::new().fg(MUTED));
    let y = inner.y + 2;
    let x = put(buf, inner.x, y, label, inner.width, Style::new().add_modifier(Modifier::BOLD));
    let room = inner.right().saturating_sub(x + 1);
    // A long name shows its end, where the typing is.
    let shown: &str = {
        let mut start = 0;
        while width(&text[start..]) > room as usize {
            start += text[start..].chars().next().map_or(1, char::len_utf8);
        }
        &text[start..]
    };
    let end = put(buf, x, y, shown, room, Style::new());
    if text.is_empty() {
        put(buf, x, y, "type a name", room, Style::new().fg(DIM));
    }
    Some(Position::new(end.min(inner.right().saturating_sub(1)), y))
}

/// The credits overlay: the song, a rule, then a screenful of its credits from the scroll
/// position (all of them when they fit).
fn credits(buf: &mut Buffer, area: Rect, c: &actions::Credits, rows: usize) {
    let note: Option<(&str, Style)> = match &c.state {
        CreditsState::Loading => Some(("Loading credits...", Style::new().fg(DIM))),
        CreditsState::Failed(why) => Some((why.as_str(), Style::new().fg(WARN))),
        CreditsState::Lines(lines) if lines.is_empty() => Some(("No credits for this song", Style::new().fg(DIM))),
        CreditsState::Lines(_) => None,
    };
    let lines: &[actions::CreditLine] = match &c.state {
        CreditsState::Lines(lines) => lines,
        _ => &[],
    };
    let shown = if note.is_some() { 1 } else { lines.len().min(rows.max(1)) };
    let widest = lines.iter().map(|l| l.text.as_str()).chain(note.map(|(s, _)| s)).chain([c.title.as_str(), c.subtitle.as_str()]);
    let w = box_width(area, widest).max(40.min(area.width));
    let h = (2 + 2 + 1 + shown).min(u16::MAX as usize) as u16;
    let inner = panel(buf, area, w, h, "Credits");
    if inner.width == 0 || inner.height < 3 {
        return;
    }
    put(buf, inner.x, inner.y, &c.title, inner.width, Style::new().add_modifier(Modifier::BOLD));
    put(buf, inner.x, inner.y + 1, &c.subtitle, inner.width, Style::new().fg(MUTED));
    let mut y = inner.y + 2;
    hline(buf, inner.x - 1, y, inner.width + 2, "─", Style::new().fg(DIM));
    y += 1;
    if let Some((text, style)) = note {
        put(buf, inner.x, y, text, inner.width, style);
        return;
    }
    let room = inner.bottom().saturating_sub(y) as usize;
    for line in lines.iter().skip(c.scroll).take(room) {
        if line.heading {
            put(buf, inner.x, y, &line.text, inner.width, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
        } else {
            put(buf, inner.x + 2, y, &line.text, inner.width.saturating_sub(2), Style::new());
        }
        y += 1;
    }
}
