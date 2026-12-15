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
use crate::look::{hline, progress, put, put_right, width, ACCENT, DIM, MUTED, SELECTED_BG, WARN};
use prestissimo_plugin::{Body, Form, Line, List, Page, Search, Tone};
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
                let right = match &row.detail {
                    Some(detail) => put_right(buf, line.right(), y, detail, x + 4, Style::new().fg(if row.dim { DIM } else { MUTED })),
                    None => line.right(),
                };
                put(buf, x, y, &row.text, right.saturating_sub(x + 1), text_style);
            }
        }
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
