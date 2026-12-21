//! The play bar: one bar, drawn by the player in every mode, for the mode's own source (see
//! [`crate::app::source`]). Two rows: the state symbol, the title and its detail on the left, and
//! on the right the marks of Apple Music's queue where they apply (shuffle, Autoplay, repeat, the
//! station), the speed when it is not 1.0x, and the volume or "muted (m)"; then the progress bar
//! with the times. A child module of `ui`, so it draws with the helpers there.

use super::{actions_ui, pages_ui, state_symbol};
use crate::app::source::{Marks, PlayView};
use crate::look::{progress, put, put_right, StackStr, ACCENT, DIM, MUTED};
use crate::volume::Volume;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use std::fmt::Write as _;

/// Draws the bar into `r` (two rows: the line, then the progress). `view` is what the mode's
/// source plays, None for nothing; `marks` and `volume` are drawn either way.
pub(super) fn draw(buf: &mut Buffer, r: Rect, view: Option<&PlayView<'_>>, marks: &Marks<'_>, volume: Volume) {
    if r.height < 2 || r.width == 0 {
        return;
    }
    let muted = Style::new().fg(MUTED);
    let dim = Style::new().fg(DIM);
    let (y1, y2) = (r.y, r.y + 1);
    // On the right: shuffle, Autoplay and repeat (Apple Music's), the speed, the volume.
    let mut right = StackStr::new();
    if marks.shuffle {
        let _ = write!(right, "shuffle  ");
    }
    if marks.autoplay {
        let _ = write!(right, "autoplay  ");
    }
    if let Some(repeat) = marks.repeat {
        let _ = write!(right, "repeat {repeat}  ");
    }
    if let Some(v) = view.filter(|v| (v.speed - 1.0).abs() > 0.005) {
        let _ = write!(right, "{:.1}x  ", v.speed);
    }
    if volume.muted() {
        let _ = write!(right, "muted (m) ");
    } else {
        let _ = write!(right, "vol {}% ", volume.percent());
    }
    let mut right_x = put_right(buf, r.right(), y1, right.as_str(), r.x, muted);
    // A station playing: its name, before the rest.
    if let Some(name) = marks.station {
        right_x = pages_ui::station_label(buf, right_x, y1, r.x, name);
    }
    let room = |x: u16| right_x.saturating_sub(x + 2);
    match view {
        None => {
            put(buf, r.x + 1, y1, "Nothing playing", room(r.x + 1), muted);
        }
        Some(v) => {
            let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
            let mut x = put(buf, r.x + 1, y1, state_symbol(v.state), 1, accent) + 1;
            x = put(buf, x, y1, &v.title, room(x), Style::new().add_modifier(Modifier::BOLD));
            if v.loved {
                x = put(buf, x, y1, " ", room(x), dim);
                x = put(buf, x, y1, actions_ui::HEART, room(x), Style::new().fg(ACCENT));
            }
            if !v.artist.is_empty() {
                x = put(buf, x, y1, " · ", room(x), dim);
                x = put(buf, x, y1, &v.artist, room(x), muted);
            }
            if !v.album.is_empty() {
                x = put(buf, x, y1, " · ", room(x), dim);
                put(buf, x, y1, &v.album, room(x), dim);
            }
        }
    }
    // Progress: elapsed, bar, duration. Nothing playing is 0:00 of 0:00.
    let (shown, total, live) = view.map_or((0.0, 0.0, false), |v| (v.position, v.length, v.live));
    progress(buf, Rect::new(r.x, y2, r.width, 1), shown, total, live);
}
