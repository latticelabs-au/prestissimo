//! Drawing building blocks in the player's look (crate::look), into the area under
//! the player's top row:
//!
//! - the screen's header on the first row and a rule on the second,
//! - the body: a list (with its search box), a page, a form or text,
//! - what the plugin plays, with its progress, when it plays something,
//! - on the last row the hints (the actions, the player's keys while it plays something, `/ search`,
//!   `Esc` and where it goes back to, and `0` with the next mode's title), or in their place the
//!   notice or the open question.
//!
//! Only the rows on screen are drawn, and rows are drawn with no heap formatting, so a list of
//! thousands of rows draws as fast as one of ten.

use super::blocks::{list_of, BlockView, Entry};
use super::pages::{cards_fit, shelf_left, ShelfPos, CARD_W};
use crate::look::{self, hline, progress, put, put_right, width, ACCENT, DIM, MUTED, SELECTED_BG, WARN};
use prestissimo_plugin::{Align, Body, Column, Form, Line, List, Page, Search, Shelves, Tone, Width};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use std::fmt::Write as _;

/// What a plugin plays, for the two rows above the hints. Filled in from the player service.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NowLine {
    /// The chapter or track, in bold.
    pub title: String,
    /// The book or album, after it.
    pub detail: String,
    pub playing: bool,
    /// Seconds into `length`.
    pub position: f64,
    pub length: f64,
    /// What plays has chapters, so `n` and `p` move between them.
    pub chapters: bool,
}

/// Draws `view` into `area`, with what plays above the hints when `now_playing` is set.
pub fn draw(buf: &mut Buffer, area: Rect, view: &BlockView, now_playing: Option<&NowLine>) {
    let area = area.intersection(buf.area);
    if area.width < 3 || area.height == 0 {
        return;
    }
    // Tabs take the first row, like Apple Music's.
    let area = if view.screen.tabs.is_empty() || area.height < 5 {
        area
    } else {
        tabs(buf, Rect { height: 1, ..area }, view);
        Rect { y: area.y + 1, height: area.height - 1, ..area }
    };
    let x = area.x + 1;
    let w = area.width - 2;
    let muted = Style::new().fg(MUTED);
    if let Some(header) = &view.screen.header {
        put(buf, x, area.y, header, w, muted);
    }
    if area.height < 3 {
        return;
    }
    hline(buf, area.x, area.y + 1, area.width, "─", Style::new().fg(DIM));
    let hints_y = area.bottom() - 1;
    // What plays needs two rows, and the body keeps at least one.
    let now = now_playing.filter(|_| area.height >= 6);
    let now_rows = if now.is_some() { 2 } else { 0 };
    let body = Rect::new(x, area.y + 2, w, area.height - 3 - now_rows);
    match &view.screen.body {
        Body::List(list) => list_rows(buf, body, view, list),
        Body::Shelves(shelves) => shelves_body(buf, body, view, shelves),
        Body::Page(page) => page_body(buf, body, view, page),
        Body::Form(form) => form_body(buf, body, view, form),
        Body::Text(lines) => text_body(buf, body, view, lines),
    }
    if let Some(now) = now {
        now_line(buf, Rect::new(area.x, hints_y - 2, area.width, 2), now);
    }
    hints(buf, Rect::new(x, hints_y, w, 1), view, now_playing);
}

/// The hint row: the question, the notice, or the keys. While the plugin plays something
/// (`now_playing`), the player's keys for it come after the actions, but for a key the screen
/// has an action on, which stays the plugin's.
fn hints(buf: &mut Buffer, r: Rect, view: &BlockView, now_playing: Option<&NowLine>) {
    if let Some((_, question)) = &view.question {
        let end = put(buf, r.x, r.y, question, r.width, Style::new().fg(WARN).add_modifier(Modifier::BOLD));
        put(buf, end, r.y, "  y yes, any other key no", r.right().saturating_sub(end), Style::new().fg(WARN));
        return;
    }
    if let Some(notice) = &view.notice {
        put(buf, r.x, r.y, notice, r.width, Style::new().fg(WARN));
        return;
    }
    let mut line = String::new();
    let next = &view.next_mode;
    match &view.screen.body {
        Body::Form(form) => {
            let _ = write!(line, "Tab next field   Enter {}   ", form.submit);
            if let Some(back) = &view.screen.back {
                let _ = write!(line, "Esc {back}   ");
            }
            if !next.is_empty() {
                let _ = write!(line, "Alt+0 {next}");
            }
        }
        _ if view.list.query.is_some() => {
            let _ = write!(line, "type to search   ↑/↓ choose   Enter open   Esc clear");
            if !next.is_empty() {
                let _ = write!(line, "   Alt+0 {next}");
            }
        }
        _ => {
            for action in &view.screen.actions {
                let _ = write!(line, "{} {}   ", action.key, action.label);
            }
            if let Some(now) = now_playing {
                // A key with an action on it stays the plugin's: its hint names the action only.
                let free = |keys: &[char]| !view.screen.actions.iter().any(|a| keys.contains(&a.key));
                if free(&[' ']) {
                    line.push_str(if now.playing { "Space pause   " } else { "Space play   " });
                }
                line.push_str("←/→ skip   ");
                if now.chapters && free(&['n', 'p']) {
                    line.push_str("n/p chapter   ");
                }
                if free(&['[', ']']) {
                    line.push_str("[ ] speed   ");
                }
                if free(&['+', '-']) {
                    line.push_str("+/- volume   ");
                }
            }
            if list_of(&view.screen).is_some_and(|l| l.search != Search::Off) {
                line.push_str("/ search   ");
            }
            if let Some(back) = &view.screen.back {
                let _ = write!(line, "Esc {back}   ");
            }
            if !next.is_empty() {
                let _ = write!(line, "0 {next}");
            }
        }
    }
    put(buf, r.x, r.y, &line, r.width, Style::new().fg(MUTED));
}

/// A list in `r`: the search box on its first row while open, then the rows from the first one
/// that keeps the cursor in view.
fn list_rows(buf: &mut Buffer, r: Rect, view: &BlockView, list: &List) {
    let state = &view.list;
    let mut r = r;
    if let Some(query) = &state.query {
        if r.height == 0 {
            return;
        }
        put(buf, r.x, r.y, "/", 1, Style::new().fg(ACCENT));
        let end = put(buf, r.x + 2, r.y, query, r.width.saturating_sub(3), Style::new());
        put(buf, end, r.y, "▏", 1, Style::new().fg(ACCENT));
        if list.search == Search::Local {
            let mut found = String::new();
            let _ = write!(found, "{} found", state.shown.iter().filter(|e| matches!(e, Entry::Row(..))).count());
            put_right(buf, r.right(), r.y, &found, end + 2, Style::new().fg(MUTED));
        }
        r = Rect::new(r.x, r.y + 1, r.width, r.height - 1);
    }
    if r.height == 0 {
        return;
    }
    let columns = layout(&list.columns, r.width.saturating_sub(2 + if state.mark_width > 0 { state.mark_width + 1 } else { 0 }));
    if let Some(columns) = &columns {
        let start = r.x + 2 + if state.mark_width > 0 { state.mark_width + 1 } else { 0 };
        for (column, &(offset, w)) in list.columns.iter().zip(columns) {
            cell(buf, start + offset, r.y, w, &column.title, column.align, look::heading_style());
        }
        r = Rect::new(r.x, r.y + 1, r.width, r.height - 1);
        if r.height == 0 {
            return;
        }
    }
    let h = r.height as usize;
    state.page.set(h);
    let len = state.shown.len();
    if len == 0 {
        let empty = if state.query.as_deref().is_some_and(|q| !q.trim().is_empty()) { "Nothing found." } else { "Nothing here." };
        put(buf, r.x, r.y, empty, r.width, Style::new().fg(MUTED));
        return;
    }
    let cursor = state.cursor.min(len - 1);
    // The last top, moved only as far as keeps the cursor in view.
    let mut top = state.top.get().min(len.saturating_sub(h));
    if cursor < top {
        top = cursor;
    } else if cursor >= top + h {
        top = cursor + 1 - h;
    }
    // A heading right above the cursor's row comes into view with it.
    if top == cursor && top > 0 && matches!(state.shown[top - 1], Entry::Heading(_)) && h > 1 {
        top -= 1;
    }
    state.top.set(top);
    let mark_w = state.mark_width;
    for (n, entry) in state.shown[top..(top + h).min(len)].iter().enumerate() {
        let y = r.y + n as u16;
        match *entry {
            Entry::Heading(s) => {
                let title = list.sections[s].title.as_deref().unwrap_or("");
                put(buf, r.x, y, title, r.width, Style::new().fg(MUTED).add_modifier(Modifier::BOLD));
            }
            Entry::Row(s, i) => {
                let row = &list.sections[s].rows[i];
                let line = Rect::new(r.x, y, r.width, 1);
                if top + n == cursor {
                    buf.set_style(Rect::new(r.x.saturating_sub(1), y, r.width + 2, 1), Style::new().bg(SELECTED_BG));
                    put(buf, r.x, y, "›", 1, Style::new().fg(ACCENT));
                }
                let text_style = if row.dim { Style::new().fg(DIM) } else { Style::new() };
                let mut x = line.x + 2;
                if mark_w > 0 {
                    if let Some(mark) = &row.mark {
                        put(buf, x, y, mark, mark_w.min(line.right().saturating_sub(x)), Style::new().fg(ACCENT));
                    }
                    x += mark_w + 1;
                }
                if let Some(columns) = &columns {
                    let last = columns.len().saturating_sub(1);
                    for (c, (&(offset, w), column)) in columns.iter().zip(&list.columns).enumerate() {
                        // A row with no cells says its text first and its detail last.
                        let text = match row.cells.get(c) {
                            Some(cell) => cell.as_str(),
                            None if row.cells.is_empty() && c == 0 => row.text.as_str(),
                            None if row.cells.is_empty() && c == last => row.detail.as_deref().unwrap_or(""),
                            None => "",
                        };
                        let style = if c == 0 || row.dim { text_style } else { Style::new().fg(if row.dim { DIM } else { MUTED }) };
                        cell(buf, x + offset, y, w, text, column.align, style);
                    }
                    continue;
                }
                let right = match &row.detail {
                    Some(detail) => put_right(buf, line.right(), y, detail, x + 4, Style::new().fg(if row.dim { DIM } else { MUTED })),
                    None => line.right(),
                };
                put(buf, x, y, &row.text, right.saturating_sub(x + 1), text_style);
            }
        }
    }
}

/// The offset and width of each column of a table in `room` cells: fixed columns keep theirs,
/// fill columns share what is left equally, one cell apart. None without columns.
fn layout(columns: &[Column], room: u16) -> Option<Vec<(u16, u16)>> {
    if columns.is_empty() {
        return None;
    }
    let gaps = columns.len() as u16 - 1;
    let fixed: u16 = columns.iter().map(|c| if let Width::Fixed(w) = c.width { w } else { 0 }).fold(0u16, u16::saturating_add);
    let fills = columns.iter().filter(|c| c.width == Width::Fill).count() as u16;
    let left = room.saturating_sub(fixed.saturating_add(gaps));
    let share = if fills > 0 { left / fills } else { 0 };
    let mut x = 0u16;
    Some(
        columns
            .iter()
            .map(|c| {
                let w = match c.width {
                    Width::Fixed(w) => w,
                    Width::Fill => share,
                };
                let at = (x, w);
                x = x.saturating_add(w).saturating_add(1);
                at
            })
            .collect(),
    )
}

/// A cell of `w` cells at `x`, aligned.
fn cell(buf: &mut Buffer, x: u16, y: u16, w: u16, text: &str, align: Align, style: Style) {
    if w == 0 {
        return;
    }
    match align {
        Align::Left => {
            put(buf, x, y, text, w, style);
        }
        Align::Right => {
            // Right aligned within its column: never past the column's end, never before its start.
            put_right(buf, x + w, y, text, x, style);
        }
    }
}

/// The tabs: "1 Home  2 Library", the selected one lit.
fn tabs(buf: &mut Buffer, r: Rect, view: &BlockView) {
    let mut x = r.x;
    for tab in &view.screen.tabs {
        x = look::tab(buf, x, r.y, r.right(), tab.key, &tab.label, tab.selected, 1);
    }
}

/// Shelves of cards, as Apple Music draws its pages (the same drawing, in `crate::look`): each
/// shelf is its header, the cards' lines and a blank row; the shelves scroll to keep the one
/// under the cursor in view.
fn shelves_body(buf: &mut Buffer, r: Rect, view: &BlockView, shelves: &Shelves) {
    if r.height == 0 {
        return;
    }
    let state = &view.shelves;
    if shelves.shelves.is_empty() {
        put(buf, r.x, r.y, "Nothing here.", r.width, Style::new().fg(MUTED));
        return;
    }
    let shelf_h = state.lines as usize + 2;
    let fit = (r.height as usize / shelf_h).max(1);
    state.fit.set(fit);
    let len = shelves.shelves.len();
    let sel = state.sel.min(len - 1);
    let mut top = state.top.get().min(len.saturating_sub(fit));
    if sel < top {
        top = sel;
    } else if sel >= top + fit {
        top = sel + 1 - fit;
    }
    state.top.set(top);
    let cards = cards_fit(r.width as usize);
    for (n, (i, shelf)) in shelves.shelves.iter().enumerate().skip(top).take(fit).enumerate() {
        let y = r.y + (n * shelf_h) as u16;
        let sr = Rect::new(r.x, y, r.width, (shelf_h as u16).min(r.bottom() - y));
        let count = shelf.cards.len();
        let item = state.item.get(i).copied().unwrap_or(0).min(count.saturating_sub(1));
        let selected = i == sel;
        let text = if selected && count > 0 { format!("{} of {count}", item + 1) } else { count.to_string() };
        look::shelf_header(buf, sr, &shelf.title, &text, selected);
        if count == 0 {
            continue;
        }
        let left = shelf_left(ShelfPos { item, left: state.left.get(i).map_or(0, |c| c.get()) }, count, cards);
        if let Some(c) = state.left.get(i) {
            c.set(left);
        }
        // Only the cards on screen are touched; a marked one makes its title here.
        let marked: Vec<(usize, String)> = (left..(left + cards).min(count)).filter_map(|c| shelf.cards[c].mark.as_ref().map(|m| (c, format!("{m} {}", shelf.cards[c].title)))).collect();
        look::shelf_cards(buf, sr, CARD_W, left, cards, count, selected.then_some(item), state.lines, |c| {
            let card = &shelf.cards[c];
            let title = marked.iter().find(|(m, _)| *m == c).map_or(card.title.as_str(), |(_, t)| t.as_str());
            let third = (card.progress.is_some() || card.detail.is_some()).then(|| (card.progress, card.detail.as_deref().unwrap_or("")));
            look::CardFace { title, second: &card.subtitle, third, lit: card.mark.is_some() }
        });
    }
}

/// A page: its title, byline, info and status, a gap, then its list.
fn page_body(buf: &mut Buffer, r: Rect, view: &BlockView, page: &Page) {
    let mut y = r.y;
    let mut line = |buf: &mut Buffer, text: &str, style: Style| {
        if y < r.bottom() {
            put(buf, r.x, y, text, r.width, style);
            y += 1;
        }
    };
    line(buf, &page.title, Style::new().add_modifier(Modifier::BOLD));
    if let Some(byline) = &page.byline {
        line(buf, byline, Style::new().fg(MUTED));
    }
    for info in &page.info {
        line(buf, info, Style::new().fg(MUTED));
    }
    if let Some(status) = &page.status {
        line(buf, status, Style::new().fg(ACCENT));
    }
    let top = (y + 1).min(r.bottom());
    list_rows(buf, Rect::new(r.x, top, r.width, r.bottom() - top), view, &page.list);
}

/// A form: its title, each field with its label (a secret as dots), then its message.
fn form_body(buf: &mut Buffer, r: Rect, view: &BlockView, form: &Form) {
    if r.height == 0 {
        return;
    }
    put(buf, r.x, r.y, &form.title, r.width, Style::new().add_modifier(Modifier::BOLD));
    let label_w = form.fields.iter().map(|f| width(&f.label) as u16).max().unwrap_or(0).clamp(4, 20).min(r.width / 3);
    let field_x = r.x + label_w + 2;
    let field_w = r.right().saturating_sub(field_x);
    let state = &view.form;
    let mut y = r.y + 2;
    for (i, field) in form.fields.iter().enumerate() {
        if y >= r.bottom() {
            return;
        }
        let focused = i == state.focus;
        put(buf, r.x, y, &field.label, label_w, if focused { Style::new().fg(ACCENT) } else { Style::new().fg(MUTED) });
        if focused {
            buf.set_style(Rect::new(field_x, y, field_w, 1), Style::new().bg(SELECTED_BG));
        }
        let value = state.values.get(i).map(String::as_str).unwrap_or("");
        // The end of a long value stays in view, where typing happens; a secret is only dots.
        let room = field_w.saturating_sub(1) as usize;
        let count = value.chars().count();
        let shown: String = if field.secret { "•".repeat(count.min(room)) } else { value.chars().skip(count.saturating_sub(room)).collect() };
        let end = put(buf, field_x, y, &shown, field_w, Style::new());
        if focused && end < r.right() {
            put(buf, end, y, "▏", 1, Style::new().fg(ACCENT));
        }
        y += 1;
    }
    let y = y + 1;
    if y < r.bottom() {
        if form.busy {
            put(buf, r.x, y, "Working...", r.width, Style::new().fg(MUTED));
        } else if let Some(message) = &form.message {
            put(buf, r.x, y, message, r.width, Style::new().fg(WARN));
        }
    }
}

fn tone(tone: Tone) -> Style {
    match tone {
        Tone::Normal => Style::new(),
        Tone::Muted => Style::new().fg(MUTED),
        Tone::Dim => Style::new().fg(DIM),
        Tone::Accent => Style::new().fg(ACCENT),
        Tone::Warn => Style::new().fg(WARN),
        Tone::Bold => Style::new().add_modifier(Modifier::BOLD),
    }
}

/// Styled lines, from the first one scrolled to.
fn text_body(buf: &mut Buffer, r: Rect, view: &BlockView, lines: &[Line]) {
    let h = r.height as usize;
    view.list.page.set(h);
    let top = view.list.cursor.min(lines.len().saturating_sub(h));
    for (n, line) in lines.iter().skip(top).take(h).enumerate() {
        let y = r.y + n as u16;
        let mut x = r.x;
        for span in &line.spans {
            x = put(buf, x, y, &span.text, r.right().saturating_sub(x), tone(span.tone));
        }
    }
}

/// What plays on the first row of `r`, its progress on the second.
fn now_line(buf: &mut Buffer, r: Rect, now: &NowLine) {
    let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let right = r.right();
    let mut x = put(buf, r.x + 1, r.y, if now.playing { "▶" } else { "❚❚" }, 2, accent) + 1;
    x = put(buf, x, r.y, &now.title, right.saturating_sub(x + 1), Style::new().add_modifier(Modifier::BOLD));
    if !now.detail.is_empty() {
        x = put(buf, x, r.y, " · ", right.saturating_sub(x + 1), Style::new().fg(DIM));
        put(buf, x, r.y, &now.detail, right.saturating_sub(x + 1), Style::new().fg(MUTED));
    }
    progress(buf, Rect::new(r.x, r.y + 1, r.width, 1), now.position, now.length, false);
}
