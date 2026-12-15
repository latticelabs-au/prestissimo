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

/// Where the length goes on the progress bar of a live broadcast.
pub const LIVE: &str = "LIVE";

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

/// A row of `w` cells of `symbol` from `x`.
#[inline]
pub fn hline(buf: &mut Buffer, x: u16, y: u16, w: u16, symbol: &str, style: Style) {
    for cx in x..x + w {
        buf[(cx, y)].set_symbol(symbol).set_style(style);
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
