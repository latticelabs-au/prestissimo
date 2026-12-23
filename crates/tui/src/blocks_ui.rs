//! Drawing building blocks in the player's look (crate::look), into the content area between the
//! player's top row and its play bar:
//!
//! - the screen's header on the first row and a rule on the second,
//! - the body: a list (with its search box), a page, a form or text.
//!
//! The play bar, the status line and the keys the player handles itself belong to the player
//! (see [`crate::app::source`]): this draws none of them. What a screen adds to the status line is
//! its own key hints ([`hints`]) and the question it asks ([`BlockView::question`]).
//!
//! Only the rows on screen are drawn, and rows are drawn with no heap formatting, so a list of
//! thousands of rows draws as fast as one of ten.

use super::blocks::{list_of, BlockView, Entry};
use super::source;
use super::pages::{cards_fit, shelf_left, ShelfPos, CARD_W};
use crate::look::{self, hline, put, put_right, width, ACCENT, DIM, MUTED, SELECTED_BG, WARN};
use prestissimo_plugin::{Align, Body, Column, Form, Line, List, Page, Search, Shelves, Tone, Width};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use std::fmt::Write as _;

/// Draws `view` into `area`: the header, a rule, then the body.
pub fn draw(buf: &mut Buffer, area: Rect, view: &BlockView) {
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
    if let Some(header) = &view.screen.header {
        title_row(buf, x, area.y, w, header);
    }
    if area.height < 3 {
        return;
    }
    hline(buf, area.x, area.y + 1, area.width, "─", Style::new().fg(DIM));
    let body = Rect::new(x, area.y + 2, w, area.height - 2);
    if view.screen.loading {
        // Said once, in the body, as Apple Music's own views say it.
        look::centered(buf, body, "Loading...", Style::new().fg(DIM));
        return;
    }
    match &view.screen.body {
        Body::List(list) => list_rows(buf, body, view, list),
        Body::Shelves(shelves) => shelves_body(buf, body, view, shelves),
        Body::Page(page) => page_body(buf, body, view, page),
        Body::Form(form) => form_body(buf, body, view, form),
        Body::Text(lines) => text_body(buf, body, view, lines),
    }
}

/// The title row, drawn by the one function Apple Music's views use ([`look::title_row`]). The
/// header holds the title as a breadcrumb ("Series › Name", the last part bold), then its count
/// or state ("Library  5,000 books"), two spaces apart; a tab then puts the rest at the right
/// edge (what is going on, the account and route).
fn title_row(buf: &mut Buffer, x: u16, y: u16, w: u16, header: &str) {
    let (left, note) = header.split_once('\t').unwrap_or((header, ""));
    let (title, count) = left.split_once("  ").map_or((left, ""), |(t, c)| (t, c));
    let mut crumbs = [""; 8];
    let mut n = 0;
    for part in title.split(" › ") {
        // A breadcrumb of more than eight parts keeps its last one in the final place.
        crumbs[n.min(7)] = part;
        n = (n + 1).min(8);
    }
    look::title_row(buf, x, x + w, y, &crumbs[..n], count, note);
}

/// The screen's own key hints for the status line, each with a rank and a place as Apple Music's
/// own hints have: its actions, `/ search`, `Esc` and where it
/// goes back to, and `0` with the next mode's title. In a form or a search box, the keys of that.
/// The status line fits them with the shared transport hints through one function
/// ([`source::fit_hints`]), so both modes drop the same ones first. Empty while a question is open
/// (the status line shows the question then).
pub fn hint_list(view: &BlockView) -> Vec<source::Hint> {
    if view.question.is_some() {
        return Vec::new();
    }
    // Ranks as Apple Music's: what the screen is for stays longest, the way to the next mode goes
    // first. Places keep the order they are said in, ahead of the player's own keys.
    let mut parts: Vec<source::Hint> = Vec::new();
    let mut add = |text: String, rank: u8| {
        let at = (parts.len() as u16).min(80) + 10;
        parts.push(source::Hint::new(text, rank, at));
    };
    let next = &view.next_mode;
    match &view.screen.body {
        Body::Form(form) => {
            add("Tab next field".into(), 0);
            add(format!("Enter {}", form.submit), 0);
            if let Some(back) = &view.screen.back {
                add(format!("Esc {back}"), 2);
            }
            if !next.is_empty() {
                add(format!("Alt+0 {next}"), 4);
            }
        }
        _ if view.list.query.is_some() => {
            add("type to search".into(), 0);
            add("↑/↓ choose".into(), 1);
            add("Enter open".into(), 0);
            add("Esc clear".into(), 0);
            if !next.is_empty() {
                add(format!("Alt+0 {next}"), 4);
            }
        }
        _ => {
            // An action on a row is not offered while no row or card is under the cursor.
            let row = view.selected_row().is_some();
            for a in view.screen.actions.iter().filter(|a| row || !a.on_row) {
                add(format!("{} {}", a.key, a.label), 2);
            }
            if list_of(&view.screen).is_some_and(|l| l.search != Search::Off) {
                add("/ search".into(), 1);
            }
            if let Some(back) = &view.screen.back {
                add(format!("Esc {back}"), 2);
            }
            if !next.is_empty() {
                add(format!("0 {next}"), 4);
            }
        }
    }
    parts
}

/// The screen's hints in one line, two spaces apart, all of them (for tests).
#[cfg(test)]
pub fn hints(view: &BlockView) -> String {
    hint_list(view).iter().map(|h| h.text.as_ref()).collect::<Vec<_>>().join("  ")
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
        // The count comes with the first character typed, as Apple Music's search box has it; it
        // was made once, as the query changed.
        if list.search == Search::Local && !query.trim().is_empty() {
            let mut found = String::new();
            match state.found {
                0 => found.push_str("no matches"),
                n => {
                    let _ = write!(found, "{n} found");
                }
            }
            put_right(buf, r.right(), r.y, &found, end + 2, Style::new().fg(MUTED));
        }
        r = Rect::new(r.x, r.y + 1, r.width, r.height - 1);
    }
    if r.height == 0 {
        return;
    }
    // An empty list has no column headings: its message takes their row, as in Apple Music's
    // empty lists, with the next step the plugin gave under it.
    if state.shown.is_empty() {
        let searching = state.query.as_deref().is_some_and(|q| !q.trim().is_empty());
        let empty = if searching { list.none_found.as_deref().unwrap_or("Nothing found") } else { "Nothing here yet" };
        let steps: Vec<&str> = list.empty.iter().map(String::as_str).collect();
        state.page.set(r.height as usize);
        look::empty_list(buf, r, empty, if searching { &[] } else { &steps });
        return;
    }
    // Where text starts, as in Apple Music's song lists; the last cell is the scrollbar's.
    let base = look::MARK_W + if state.mark_width > 0 { state.mark_width + 1 } else { 0 };
    let columns = layout(&list.columns, r.width.saturating_sub(base + 1));
    if let Some(columns) = &columns {
        let start = r.x + base;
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
                    buf.set_style(Rect::new(r.x, y, r.width, 1), Style::new().bg(SELECTED_BG));
                }
                // The row playing is lit as Apple Music lights its playing song.
                let lit = row.mark.as_deref().is_some_and(look::lights);
                let (text_style, side_style) = if row.dim {
                    (Style::new().fg(DIM), Style::new().fg(DIM))
                } else if lit {
                    (Style::new().fg(ACCENT).add_modifier(Modifier::BOLD), Style::new().fg(ACCENT))
                } else {
                    (Style::new(), Style::new().fg(MUTED))
                };
                let mut x = line.x + look::MARK_W;
                if mark_w > 0 {
                    if let Some(mark) = &row.mark {
                        put(buf, line.x + 1, y, mark, mark_w.min(line.right().saturating_sub(line.x + 1)), Style::new().fg(ACCENT));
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
                        let style = if c == 0 { text_style } else { side_style };
                        cell(buf, x + offset, y, w, text, column.align, style);
                    }
                    continue;
                }
                let right = match &row.detail {
                    Some(detail) => put_right(buf, line.right().saturating_sub(1), y, detail, x + 4, side_style),
                    None => line.right().saturating_sub(1),
                };
                put(buf, x, y, &row.text, right.saturating_sub(x + 1), text_style);
            }
        }
    }
    look::scrollbar(buf, r, len, top);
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
        look::empty_list(buf, r, "Nothing here yet", &[]);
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
            look::CardFace { title, second: &card.subtitle, third, lit: card.mark.as_deref().is_some_and(look::lights) }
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
    if let Some(actions) = &page.actions {
        // As Apple Music's album page draws "▶ Play (P)   ⤮ Shuffle (S)".
        line(buf, actions, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
    }
    if let Some(status) = &page.status {
        line(buf, status, Style::new().fg(ACCENT));
    }
    // A page whose list has no sections yet (its rows are being read) draws no list at all; a
    // section with no rows still says "Nothing here yet".
    if page.list.sections.is_empty() {
        return;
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
