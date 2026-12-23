//! Drawing Settings (SETTINGS track, see crate::app::settings): its title row, its page of
//! sections (each item's name on the left and where it stands on the right, the selected one
//! marked), the line under the page that says what the selected item does, a plugin's settings
//! page or the marketplace in its place when one is open, and the boxes over the screen: every
//! key (`?`), and the question before signing out, unlinking claude.ai or removing a plugin.
//!
//! A child module of crate::ui (declared there), so it draws with the helpers there. Only the
//! rows on screen are touched.

use super::{put, put_right, scrollbar, width, ACCENT, DIM, MUTED, SELECTED_BG, WARN};
use crate::look::panel;
use crate::app::pages::wrap;
use crate::app::settings::{Row, Tone, KEYS, VERSION};
use crate::app::App;
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};

const GOOD: Color = Color::Green;

/// The title row: "Settings" (or "Settings › Plugins › <name>" on a plugin's page), and the
/// version on the right.
pub(super) fn title<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>) {
    // The shared title row: "Settings › Plugins › Name" as a breadcrumb, the version at the right.
    let title = app.plugin_page_title();
    let crumbs: Vec<&str> = title.as_deref().unwrap_or("Settings").split(" › ").collect();
    let version = format!("Prestissimo {VERSION}");
    crate::look::title_row(buf, r.x + 1, r.right().saturating_sub(1), r.y, &crumbs, "", &version);
}

fn tone_style(tone: Tone) -> Style {
    match tone {
        Tone::On => Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        Tone::Off | Tone::Muted => Style::new().fg(MUTED),
        Tone::Choice => Style::new().fg(ACCENT),
        Tone::Plain => Style::new(),
        Tone::Good => Style::new().fg(GOOD),
        Tone::Warn => Style::new().fg(WARN),
        Tone::Action => Style::new().fg(DIM),
    }
}

/// The page in `area` (the view's body): its rows from the first one shown, then, on the last
/// line, what the selected item does. Or a plugin's settings page, drawn as a block screen (its
/// keys are on the status line, its questions in the question box).
pub(super) fn body<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>) {
    if area.height == 0 || area.width < 12 {
        return;
    }
    if let Some(page) = app.settings().plugins.page.as_ref() {
        crate::app::blocks_ui::draw_in_settings(buf, area, &page.view);
        return;
    }
    if let Some(market) = app.settings().plugins.market.as_ref() {
        crate::app::blocks_ui::draw_in_settings(buf, area, &market.view);
        return;
    }
    // What the selected item does is wrapped under the page, up to 3 lines; the list gives up
    // the rows for it.
    let about = app.settings_about();
    let about_lines = if about.is_empty() { Vec::new() } else { wrap(&about, area.width.saturating_sub(2) as usize, 3) };
    let list = Rect { height: area.height.saturating_sub(about_lines.len().max(1) as u16), ..area };
    let s = app.settings();
    let (h, len) = (list.height as usize, s.rows.len());
    // The app keeps the selection in view; still, never draw past the end or without it.
    let mut top = s.cursor.top.min(len.saturating_sub(h));
    if h > 0 && s.cursor.selected >= top + h {
        top = s.cursor.selected + 1 - h;
    }
    top = top.min(s.cursor.selected);
    let right = area.right().saturating_sub(1);
    // The label column fits the longest label of the page.
    let longest = s.rows.iter().filter_map(|r| if let Row::Item(item) = r { Some(width(app.settings_label(*item))) } else { None }).max().unwrap_or(0);
    let (label_x, label_w, value_x) = crate::look::columns(area, longest);
    let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    for (n, i) in (top..(top + h).min(len)).enumerate() {
        let y = list.y + n as u16;
        match s.rows[i] {
            Row::Gap => {}
            Row::Header(section) => crate::look::section_header(buf, area.x + 1, right, y, section.title()),
            Row::Item(item) => {
                let selected = i == s.cursor.selected;
                if selected {
                    buf.set_style(Rect::new(area.x, y, area.width, 1), Style::new().bg(SELECTED_BG));
                    put(buf, area.x + 1, y, "›", 1, accent);
                }
                // A plugin that did not load is a dim row.
                let dim = app.settings_dim(item);
                let label_style = if dim {
                    Style::new().fg(DIM)
                } else if !item.selectable() {
                    Style::new().fg(MUTED)
                } else if selected {
                    accent
                } else {
                    Style::new()
                };
                put(buf, label_x, y, app.settings_label(item), label_w.saturating_sub(1), label_style);
                let (value, tone) = app.settings_value(item);
                let shown = if selected && tone == Tone::Choice { format!("‹ {value} ›") } else { value };
                let end = put(buf, value_x, y, &shown, right.saturating_sub(value_x), if dim { Style::new().fg(DIM) } else { tone_style(tone) });
                if selected && tone == Tone::Action && shown.is_empty() {
                    put_right(buf, right, y, "enter", end, Style::new().fg(DIM));
                }
            }
        }
    }
    scrollbar(buf, list, len, top);
    let first = area.bottom().saturating_sub(about_lines.len().max(1) as u16);
    for (n, line) in about_lines.iter().enumerate() {
        put(buf, area.x + 1, first + n as u16, line, area.width.saturating_sub(2), Style::new().fg(DIM));
    }
}

/// The keys overlay or Settings' question over the screen; None when neither is open.
pub(super) fn overlay<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>) -> Option<Option<Position>> {
    let s = app.settings();
    if let Some(scroll) = s.keys {
        keys(buf, area, app, scroll);
        return Some(None);
    }
    // A question is the harness's one question box, drawn by `ui`.
    s.confirm.as_ref().map(|_| None)
}

/// Every key, from the entry `scroll`: headings, then each key and what it does. The box is as
/// wide as its longest line needs (up to the content width minus 4); a description that does not
/// fit wraps under its own column. Only the entries drawn are wrapped, from the first one shown
/// until the box is full. The scroll thumb stands on the right border itself.
fn keys<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>, scroll: usize) {
    let key_w = KEYS.iter().filter(|(k, _)| !k.is_empty()).map(|(k, _)| width(k)).max().unwrap_or(0) as u16 + 2;
    let desc_w = KEYS.iter().map(|(_, d)| width(d)).max().unwrap_or(0) as u16;
    let w = (1 + key_w + desc_w + 4).min(area.width.saturating_sub(4)).max(20.min(area.width));
    // As tall as the entries unwrapped, or the content area: wrapping only ever adds lines.
    let h = (KEYS.len() + 2).min(area.height.saturating_sub(2).max(3) as usize) as u16;
    let inner = panel(buf, area, w, h, "Keys");
    if inner.width < 12 || inner.height == 0 {
        return;
    }
    let shown = inner.height as usize;
    let key_w = key_w.min(inner.width / 2);
    let desc_x = inner.x + 1 + key_w;
    let desc_room = inner.width.saturating_sub(1 + key_w).max(4);
    // The lines an entry takes: one for a heading or a description that fits.
    let lines_of = |i: usize| -> usize {
        let (k, what) = KEYS[i];
        if k.is_empty() || width(what) <= desc_room as usize {
            1
        } else {
            wrap(what, desc_room as usize, shown).len().max(1)
        }
    };
    // The last first-entry that still shows the end of the list whole: walk back from the end.
    let (mut first_max, mut used) = (KEYS.len(), 0);
    while first_max > 0 {
        let n = lines_of(first_max - 1);
        if used + n > shown {
            break;
        }
        used += n;
        first_max -= 1;
    }
    app.note_keys_max(first_max);
    let top = scroll.min(first_max);
    let mut y = inner.y;
    for &(k, what) in KEYS.iter().skip(top) {
        if y >= inner.bottom() {
            break;
        }
        if k.is_empty() {
            put(buf, inner.x, y, what, inner.width, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
            y += 1;
            continue;
        }
        put(buf, inner.x + 1, y, k, key_w.saturating_sub(1), Style::new().add_modifier(Modifier::BOLD));
        if width(what) <= desc_room as usize {
            put(buf, desc_x, y, what, desc_room, Style::new());
            y += 1;
        } else {
            for part in wrap(what, desc_room as usize, shown) {
                if y >= inner.bottom() {
                    break;
                }
                put(buf, desc_x, y, &part, desc_room, Style::new());
                y += 1;
            }
        }
    }
    if KEYS.len() > shown {
        scrollbar(buf, Rect { width: inner.width + 2, ..inner }, KEYS.len(), top);
    }
}
