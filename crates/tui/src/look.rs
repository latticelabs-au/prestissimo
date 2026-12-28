//! The player's look: its colours and the small drawing helpers its own screens use, and the
//! building blocks plugins' screens are drawn with, so a plugin's screen looks like the rest of
//! Prestissimo. Drawing goes straight into the frame buffer with no heap formatting.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use std::fmt::Write as _;

/// Highlights: the playing song, the progress bar, headings that matter.
pub const ACCENT: Color = Color::Rgb(250, 45, 85);
/// Secondary text.
pub const MUTED: Color = Color::Gray;
/// Rules, blank parts of bars, the least important text.
pub const DIM: Color = Color::DarkGray;
/// The selected row's background.
pub const SELECTED_BG: Color = Color::Rgb(46, 46, 58);
/// Warnings and failures.
pub const WARN: Color = Color::Yellow;
/// The faint box behind a form field's value, so an empty field still shows where it is. The
/// focused field has [`SELECTED_BG`] instead.
pub const FIELD_BG: Color = Color::Rgb(30, 30, 40);

/// Where a row's text starts, right of its mark: Apple Music's song lists and a plugin's lists
/// and tables alike.
pub const MARK_W: u16 = 3;
/// The mark of the row playing, which lights the row.
pub const PLAYING_MARK: &str = "▶";
/// The mark of the row held and paused: it lights the row too.
pub const PAUSED_MARK: &str = "‖";

/// Whether `mark` is the playing or the paused mark: the row or card that carries it is lit.
pub fn lights(mark: &str) -> bool {
    mark == PLAYING_MARK || mark == PAUSED_MARK
}

/// The mark beside an explicit song or album, as Apple Music's E: a bold E on a dim block, in the
/// colours of the dim and muted text, so it reads on a selected row and a lit one alike.
pub const EXPLICIT_MARK: &str = "E";
/// The cells it takes after a title: a space and the mark.
pub const EXPLICIT_ROOM: u16 = 2;
/// A title cut to fit the mark keeps at least this many cells, or the mark is left off a column
/// too narrow to show both.
const EXPLICIT_MIN_TITLE: u16 = 4;

/// The style of [`EXPLICIT_MARK`].
pub fn explicit_style() -> Style {
    Style::new().fg(MUTED).bg(DIM).add_modifier(Modifier::BOLD)
}

/// [`put`] for the name of a song or an album: `s` in at most `max` cells and, when `explicit`,
/// [`EXPLICIT_MARK`] right after it (the name gives up [`EXPLICIT_ROOM`] cells for it, so a long
/// name is cut before the mark, never over it). A column too narrow for both shows the name
/// alone. Constant time beyond what `put` does; returns the next x.
#[inline]
pub fn put_named(buf: &mut Buffer, x: u16, y: u16, s: &str, max: u16, style: Style, explicit: bool) -> u16 {
    if !explicit || max < EXPLICIT_ROOM + EXPLICIT_MIN_TITLE {
        return put(buf, x, y, s, max, style);
    }
    let end = put(buf, x, y, s, max - EXPLICIT_ROOM, style);
    // Inside the column, and inside the frame (a column may run to its edge).
    let at = end + 1;
    if at < x.saturating_add(max).min(buf.area.right()) {
        buf[(at, y)].set_symbol(EXPLICIT_MARK).set_style(explicit_style());
    }
    end + EXPLICIT_ROOM
}

/// Where the length goes on the progress bar of a live broadcast.
pub const LIVE: &str = "LIVE";

/// The scrollbar down the right edge of the rows in `r`: `len` rows, the first shown is `top`.
/// Apple Music's lists and a plugin's share it. Nothing when every row fits.
pub fn scrollbar(buf: &mut Buffer, r: Rect, len: usize, top: usize) {
    let h = r.height as usize;
    if len <= h || h == 0 {
        return;
    }
    let x = r.right() - 1;
    let thumb = (h * h / len).max(1);
    let start = (top * (h - thumb)) / (len - h).max(1);
    for i in 0..h {
        let (sym, color) = if i >= start && i < start + thumb { ("┃", MUTED) } else { ("│", DIM) };
        buf[(x, r.y + i as u16)].set_symbol(sym).set_style(Style::new().fg(color));
    }
}

/// The one panel every overlay is drawn in (the actions menu, the picker, the naming box, the
/// credits, the keys list and every question): a bordered box of `w` by `h` cells centred in
/// `area` (the content area, between the top row and the play bar), with `title` on its top
/// edge. Everything under it, and a margin of 2 columns either side and 1 row above and below,
/// is cleared, so no fragment of the screen touches the border; the margin is clipped to `area`.
/// Returns the inside (a cell of padding left and right), empty when the box is too small to
/// draw. O(the box's perimeter plus its area), which is the cells it covers anyway.
pub fn panel(buf: &mut Buffer, area: Rect, w: u16, h: u16, title: &str) -> Rect {
    let area = area.intersection(buf.area);
    // Leave room for the margin where the area has it.
    let w = w.min(if area.width >= 10 { area.width - 4 } else { area.width });
    let h = h.min(if area.height >= 5 { area.height - 2 } else { area.height });
    let r = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    let margin = Rect::new(r.x.saturating_sub(2), r.y.saturating_sub(1), w + 4, h + 2).intersection(area);
    for y in margin.top()..margin.bottom() {
        for x in margin.left()..margin.right() {
            buf[(x, y)].reset();
        }
    }
    if w < 6 || h < 3 {
        return Rect::new(r.x, r.y, 0, 0);
    }
    let edge = Style::new().fg(MUTED);
    let (right, bottom) = (r.right() - 1, r.bottom() - 1);
    hline(buf, r.x + 1, r.y, w - 2, "─", edge);
    hline(buf, r.x + 1, bottom, w - 2, "─", edge);
    for y in r.y + 1..bottom {
        buf[(r.x, y)].set_symbol("│").set_style(edge);
        buf[(right, y)].set_symbol("│").set_style(edge);
    }
    for (x, y, corner) in [(r.x, r.y, "┌"), (right, r.y, "┐"), (r.x, bottom, "└"), (right, bottom, "┘")] {
        buf[(x, y)].set_symbol(corner).set_style(edge);
    }
    let x = put(buf, r.x + 1, r.y, " ", w - 2, edge);
    let x = put(buf, x, r.y, title, right.saturating_sub(x + 1), Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
    put(buf, x, r.y, " ", right.saturating_sub(x), edge);
    Rect::new(r.x + 2, r.y + 1, w - 4, h - 2)
}

/// A short string formatted on the stack.
pub struct StackStr {
    buf: [u8; 64],
    len: usize,
}

impl StackStr {
    #[inline]
    pub fn new() -> Self {
        StackStr { buf: [0; 64], len: 0 }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl Default for StackStr {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Write for StackStr {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let b = s.as_bytes();
        if self.len + b.len() > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        Ok(())
    }
}

/// Seconds as `m:ss`, or `h:mm:ss` from an hour on.
pub fn clock(secs: f64) -> StackStr {
    let t = if secs.is_finite() && secs > 0.0 { secs as u64 } else { 0 };
    let mut s = StackStr::new();
    let _ = if t >= 3600 {
        write!(s, "{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        write!(s, "{}:{:02}", t / 60, t % 60)
    };
    s
}

/// Cells `s` takes on screen.
#[inline]
pub fn width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Writes `s` in at most `max` cells, ending with an ellipsis when cut; returns the next x.
#[inline]
pub fn put(buf: &mut Buffer, x: u16, y: u16, s: &str, max: u16, style: Style) -> u16 {
    if max == 0 || s.is_empty() {
        return x;
    }
    // A UTF-8 string is never wider than its byte length, so short strings skip the width scan.
    if s.len() <= max as usize || width(s) <= max as usize {
        return buf.set_stringn(x, y, s, max as usize, style).0;
    }
    let (end, _) = buf.set_stringn(x, y, s, max as usize - 1, style);
    buf.set_stringn(end, y, "…", 1, style).0
}

/// Writes `s` so it ends at `right` (exclusive); returns its start x.
#[inline]
pub fn put_right(buf: &mut Buffer, right: u16, y: u16, s: &str, min_x: u16, style: Style) -> u16 {
    let w = width(s) as u16;
    let x = right.saturating_sub(w).max(min_x);
    put(buf, x, y, s, right.saturating_sub(x), style);
    x
}

/// `text` on the row a third of the way down `area`, centred.
pub fn centered(buf: &mut Buffer, area: Rect, text: &str, style: Style) {
    if area.height == 0 {
        return;
    }
    let w = (width(text) as u16).min(area.width);
    let x = area.x + (area.width - w) / 2;
    put(buf, x, area.y + area.height / 3, text, area.width, style);
}

/// What an empty list says, in every mode: `text` centred in dim, and under it the next step, if
/// there is one, in `steps` (broken only between its parts, so a part stays whole on any list
/// wide enough to show it).
pub fn empty_list(buf: &mut Buffer, area: Rect, text: &str, steps: &[&str]) {
    centered(buf, area, text, Style::new().fg(DIM));
    let top = area.y + area.height / 3 + 1;
    let room = (area.y + area.height).saturating_sub(top);
    // The list's last column is the scroll bar's, and the lyrics border stands on it.
    let usable = area.width.saturating_sub(1);
    let mut lines: Vec<String> = Vec::with_capacity(steps.len());
    for part in steps {
        match lines.last_mut() {
            Some(last) if width(last) + 1 + width(part) <= usable as usize => {
                last.push(' ');
                last.push_str(part);
            }
            _ => lines.push((*part).to_string()),
        }
    }
    for (i, line) in lines.iter().take(room as usize).enumerate() {
        let w = (width(line) as u16).min(usable);
        put(buf, area.x + (usable - w) / 2, top + i as u16, line, usable, Style::new().fg(DIM));
    }
}

/// The title row of every view, Apple Music's and a plugin's alike: where it is as a breadcrumb
/// (the last part bold, the ones before it muted; a long one keeps the first part and the last
/// two, the rest an ellipsis), then its `count` in muted ("5,000 books"), and at the right edge a
/// `note` in muted (what is going on: "Updating...", "Loading...", an account). Both run from `x`
/// to `right` (exclusive); the note keeps at most half of that.
pub fn title_row(buf: &mut Buffer, x: u16, right: u16, y: u16, crumbs: &[&str], count: &str, note: &str) {
    let heading = Style::new().add_modifier(Modifier::BOLD);
    let muted = Style::new().fg(MUTED);
    let note_w = (width(note) as u16).min(right.saturating_sub(x) / 2);
    let end = if note_w == 0 { right } else { right.saturating_sub(note_w + 2).max(x) };
    let room = |at: u16| end.saturating_sub(at);
    let n = crumbs.len();
    let mut at = x;
    for (i, name) in crumbs.iter().enumerate() {
        if n > 3 && i > 0 && i < n - 2 {
            if i == 1 {
                at = put(buf, at, y, " › …", room(at), muted);
            }
            continue;
        }
        if i > 0 {
            at = put(buf, at, y, " › ", room(at), muted);
        }
        at = put(buf, at, y, name, room(at), if i + 1 == n { heading } else { muted });
    }
    if !count.is_empty() {
        at = put(buf, at, y, "  ", room(at), muted);
        put(buf, at, y, count, room(at), muted);
    }
    if note_w > 0 {
        put_right(buf, right, y, note, right - note_w, muted);
    }
}

/// A section's header on row `y`, from `x` to `right` (exclusive): its title in the accent
/// colour, bold, and a rule running to the right edge. Settings' sections and a plugin's
/// settings page or the marketplace under Settings draw it.
pub fn section_header(buf: &mut Buffer, x: u16, right: u16, y: u16, title: &str) {
    let end = put(buf, x, y, title, right.saturating_sub(x), Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
    if right > end + 2 {
        hline(buf, end + 1, y, right - end - 1, "─", Style::new().fg(DIM));
    }
}

/// The columns of a page of labels and values in `area`: where the labels start, how wide the
/// label column is, and where the values start. The label column fits the longest label
/// (`longest` cells) and two more, at most half the width, and the values get the rest. Settings'
/// pages and every plugin form share it, so they line up.
pub fn columns(area: Rect, longest: usize) -> (u16, u16, u16) {
    let label_x = area.x + 3;
    let wide = (longest as u16).saturating_add(2).max(10);
    let label_w = wide.min(area.width / 2).min(area.width.saturating_sub(8));
    (label_x, label_w, label_x + label_w)
}

/// A row of `w` cells of `symbol` from `x`.
#[inline]
pub fn hline(buf: &mut Buffer, x: u16, y: u16, w: u16, symbol: &str, style: Style) {
    for cx in x..x + w {
        buf[(cx, y)].set_symbol(symbol).set_style(style);
    }
}

/// The progress row with nothing playing: a dim rule, with no times.
pub fn idle_progress(buf: &mut Buffer, r: Rect) {
    if r.width > 2 {
        hline(buf, r.x + 1, r.y, r.width - 2, "─", Style::new().fg(DIM));
    }
}

/// The progress line on the first row of `r`: elapsed, the bar, and the length (or LIVE).
pub fn progress(buf: &mut Buffer, r: Rect, shown: f64, total: f64, live: bool) {
    let muted = Style::new().fg(MUTED);
    let dim = Style::new().fg(DIM);
    let mut left = StackStr::new();
    let _ = write!(left, " {} ", clock(shown).as_str());
    // A live broadcast has no length: LIVE where the length goes.
    let mut end = StackStr::new();
    if live {
        let _ = write!(end, " {LIVE} ");
    } else {
        let _ = write!(end, " {} ", clock(total).as_str());
    }
    let bx = put(buf, r.x, r.y, left.as_str(), r.width, muted);
    let ex = put_right(buf, r.right(), r.y, end.as_str(), bx, if live { Style::new().fg(ACCENT).add_modifier(Modifier::BOLD) } else { muted });
    let bw = ex.saturating_sub(bx);
    let filled = if total > 0.0 { ((shown / total).clamp(0.0, 1.0) * bw as f64).round() as u16 } else { 0 };
    hline(buf, bx, r.y, filled, "━", Style::new().fg(ACCENT));
    hline(buf, bx + filled, r.y, bw - filled, "─", dim);
}

// ---- shared by Apple Music's pages and the blocks a plugin publishes ----

/// The style of a column heading: song lists and plugin tables draw theirs the same way.
pub fn heading_style() -> Style {
    Style::new().fg(DIM).add_modifier(Modifier::BOLD)
}

/// One tab, "key label", from `x` on row `y` with a space before it: in the accent colour,
/// bold and underlined when selected. Returns where the next tab starts (`trail` spaces after
/// this one). Apple Music's tabs and a plugin's draw here.
#[allow(clippy::too_many_arguments)]
pub fn tab(buf: &mut Buffer, x: u16, y: u16, right: u16, key: impl std::fmt::Display, label: &str, selected: bool, trail: u16) -> u16 {
    let style = if selected { Style::new().fg(ACCENT).add_modifier(Modifier::BOLD | Modifier::UNDERLINED) } else { Style::new().fg(MUTED) };
    let mut text = StackStr::new();
    // An empty label is the digit-only form of a narrow row.
    if label.is_empty() {
        let _ = write!(text, "{key}");
    } else {
        let _ = write!(text, "{key} {label}");
    }
    put(buf, x + 1, y, text.as_str(), right.saturating_sub(x + 1), style) + trail
}

/// A shelf's header on the first row of `r`: its title, a rule, and `count` ("3 of 12" on the
/// shelf selected, the number of cards on the others) at the right.
pub fn shelf_header(buf: &mut Buffer, r: Rect, title: &str, count: &str, selected: bool) {
    let right = r.right().saturating_sub(1);
    let title_style = if selected { Style::new().fg(ACCENT).add_modifier(Modifier::BOLD) } else { Style::new().add_modifier(Modifier::BOLD) };
    let x = put(buf, r.x + 2, r.y, title, right.saturating_sub(r.x + 2), title_style);
    let count_x = put_right(buf, right, r.y, count, x + 2, Style::new().fg(MUTED));
    if count_x > x + 3 {
        hline(buf, x + 1, r.y, count_x - x - 2, "─", Style::new().fg(DIM));
    }
}

/// What a card says.
pub struct CardFace<'a> {
    pub title: &'a str,
    /// The line under the title.
    pub second: &'a str,
    /// The third line: a progress bar (0 to 1) and words after it. Drawn only where the caller
    /// allows a third line.
    pub third: Option<(Option<f32>, &'a str)>,
    /// Drawn in the accent colour (the song playing).
    pub lit: bool,
    /// An explicit song or album: [`EXPLICIT_MARK`] follows the title.
    pub explicit: bool,
}

/// The cards `left..left + cards` of a shelf of `n`, on the rows of `r` under its header: they
/// share the room between the two margins (the cells `r` has but 2 each side), each two cells of
/// it the gap, the first few one cell wider when it does not divide. The one at `on` is
/// selected, with `‹` at the left edge and `›` in the last column of the header's count where
/// more are off either side. `lines` is how many rows a card takes (2, or 3 with a third line).
#[allow(clippy::too_many_arguments)]
pub fn shelf_cards<'a>(buf: &mut Buffer, r: Rect, left: usize, cards: usize, n: usize, on: Option<usize>, lines: u16, face: impl Fn(usize) -> CardFace<'a>) {
    if r.height < 2 {
        return;
    }
    let room = (r.width as usize).saturating_sub(4);
    let (each, extra) = (room / cards.max(1), room % cards.max(1));
    for (j, i) in (left..(left + cards).min(n)).enumerate() {
        let card_w = (each + usize::from(j < extra)).max(3);
        let text_w = (card_w - 2) as u16;
        let cx = r.x + 2 + (j * each + j.min(extra)) as u16;
        let card = face(i);
        let selected = on == Some(i);
        if selected {
            buf.set_style(Rect::new(cx - 1, r.y + 1, text_w + 2, (r.height - 1).min(lines)), Style::new().bg(SELECTED_BG));
        }
        let name_style = if selected {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else if card.lit {
            Style::new().fg(ACCENT)
        } else {
            Style::new()
        };
        put_named(buf, cx, r.y + 1, card.title, text_w, name_style, card.explicit);
        if r.height >= 3 {
            put(buf, cx, r.y + 2, card.second, text_w, Style::new().fg(MUTED));
        }
        if let (true, Some((bar, words))) = (r.height >= 4 && lines >= 3, card.third) {
            let mut x = cx;
            if let Some(done) = bar {
                const BAR: u16 = 6;
                let filled = ((done.clamp(0.0, 1.0) * BAR as f32).round() as u16).min(BAR);
                hline(buf, x, r.y + 3, filled, "━", Style::new().fg(ACCENT));
                hline(buf, x + filled, r.y + 3, BAR - filled, "─", Style::new().fg(DIM));
                x += BAR + 1;
            }
            put(buf, x, r.y + 3, words, (cx + text_w).saturating_sub(x), Style::new().fg(MUTED));
        }
    }
    let marks = Style::new().fg(MUTED).add_modifier(Modifier::BOLD);
    if left > 0 {
        put(buf, r.x, r.y + 1, "‹", 1, marks);
    }
    if left + cards < n {
        put(buf, r.right().saturating_sub(2), r.y + 1, "›", 1, marks);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(buf: &Buffer) -> String {
        buf.content.iter().map(|c| c.symbol()).collect()
    }

    #[test]
    fn clock_counts_minutes_then_hours() {
        assert_eq!(clock(0.0).as_str(), "0:00");
        assert_eq!(clock(62.9).as_str(), "1:02");
        assert_eq!(clock(3725.0).as_str(), "1:02:05");
        assert_eq!(clock(f64::NAN).as_str(), "0:00");
    }

    #[test]
    fn the_explicit_mark_follows_the_name_and_never_covers_it() {
        let line = |buf: &Buffer| -> String { (0..buf.area.width).map(|x| buf[(x, 0)].symbol()).collect() };
        // A short name: the mark right after it, in its own style.
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 1));
        let end = put_named(&mut buf, 2, 0, "Name", 12, Style::new(), true);
        assert_eq!(end, 2 + 4 + EXPLICIT_ROOM);
        assert_eq!(line(&buf).trim_end(), "  Name E");
        let mark = &buf[(7, 0)];
        assert_eq!((mark.symbol(), mark.fg, mark.bg), (EXPLICIT_MARK, MUTED, DIM));
        assert!(mark.modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(6, 0)].bg, Color::Reset, "the space before it is plain");
        // A long name is cut before the mark and the mark stays inside the column.
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 1));
        let end = put_named(&mut buf, 0, 0, "A much longer name than fits", 12, Style::new(), true);
        assert_eq!(line(&buf).trim_end(), "A much lo… E");
        assert_eq!(end, 12);
        // Not explicit: exactly what `put` writes.
        let (mut a, mut b) = (Buffer::empty(Rect::new(0, 0, 20, 1)), Buffer::empty(Rect::new(0, 0, 20, 1)));
        assert_eq!(put_named(&mut a, 1, 0, "A much longer name than fits", 12, Style::new(), false), put(&mut b, 1, 0, "A much longer name than fits", 12, Style::new()));
        assert_eq!(a, b);
        // A column too narrow for the name and the mark shows the name alone.
        let mut narrow = Buffer::empty(Rect::new(0, 0, 20, 1));
        put_named(&mut narrow, 0, 0, "Name", EXPLICIT_ROOM + EXPLICIT_MIN_TITLE - 1, Style::new(), true);
        assert!(!line(&narrow).contains(EXPLICIT_MARK));
        // A column that runs past the frame's edge is never written to past it.
        let mut edge = Buffer::empty(Rect::new(0, 0, 10, 1));
        put_named(&mut edge, 6, 0, "Name", 12, Style::new(), true);
        assert_eq!(line(&edge).trim_end(), "      Name");
    }

    #[test]
    fn put_cuts_with_an_ellipsis_and_progress_fills_its_row() {
        let area = Rect::new(0, 0, 30, 2);
        let mut buf = Buffer::empty(area);
        assert_eq!(put(&mut buf, 0, 0, "A long book title", 8, Style::new()), 8);
        progress(&mut buf, Rect::new(0, 1, 30, 1), 60.0, 120.0, false);
        let s = text(&buf);
        assert!(s.starts_with("A long …"), "{s}");
        assert!(s.contains("1:00") && s.contains("2:00") && s.contains('━'), "{s}");
        let mut live = Buffer::empty(Rect::new(0, 0, 30, 1));
        progress(&mut live, Rect::new(0, 0, 30, 1), 5.0, 0.0, true);
        assert!(text(&live).contains(LIVE));
    }
}
