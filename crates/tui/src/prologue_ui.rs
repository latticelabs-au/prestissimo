//! Prologue uses the phone's current media timeline. It may be one chapter.
use super::{hline, progress, put, put_right, Buffer, Modifier, Rect, Style, ACCENT, DIM, MUTED, SELECTED_BG, WARN};
use crate::app::prologue::{Screen, Track};
use ratatui::widgets::{Paragraph, Widget, Wrap};
use std::time::Instant;

pub(super) fn draw(buf: &mut Buffer, area: Rect, screen: &Screen, notice: Option<&str>) {
    let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let muted = Style::new().fg(MUTED);
    let dim = Style::new().fg(DIM);
    let x = area.x + 1;
    let width = area.width - 2;
    put(buf, x, area.y, "Prologue", width, accent);
    let back = if matches!(screen, Screen::Connected { .. }) { "Esc disconnect" } else { "Esc back" };
    put_right(buf, area.right() - 1, area.y, back, x + 9, muted);
    hline(buf, area.x, area.y + 1, area.width, "─", dim);
    let body = Rect::new(x, area.y + 2, width, area.height - 4);
    let message = |buf: &mut Buffer, text: &str, style| {
        Paragraph::new(text).wrap(Wrap { trim: true }).style(style).render(body, buf);
    };
    let hints = match screen {
        Screen::Searching => {
            message(buf, "Finding paired phones...", muted);
            ""
        }
        Screen::Phones { names, selected } => {
            put(buf, x, body.y, "Listen on this PC", width, Style::new().add_modifier(Modifier::BOLD));
            let mut first = body.y + 1;
            if width >= 44 && body.height >= 6 {
                put(buf, x, first, "All phone audio will play through this PC.", width, muted);
                put(buf, x, first + 1, "Choose your book in Prologue on the phone.", width, muted);
                first += 3;
            }
            let rows = (body.bottom() - first) as usize;
            let top = (selected + 1).saturating_sub(rows);
            for (n, name) in names.iter().enumerate().skip(top).take(rows) {
                let y = first + (n - top) as u16;
                if n == *selected {
                    buf.set_style(Rect::new(x, y, width, 1), Style::new().bg(SELECTED_BG));
                    put(buf, x, y, "›", 1, accent);
                }
                put(buf, x + 2, y, name, width - 2, Style::new());
            }
            "Enter connect   ↑/↓ choose   b Bluetooth settings   r refresh   q quit"
        }
        Screen::Connecting(phone) => {
            message(buf, &format!("Connecting to {phone}..."), muted);
            "Esc cancel"
        }
        Screen::Failed(why) => {
            message(buf, why, Style::new().fg(WARN));
            "r retry   b Bluetooth settings   q quit"
        }
        Screen::Connected { phone, media, message: status } => {
            if let Some(track) = &media.track {
                now_playing(buf, body, track);
                if !status.is_empty() {
                    put(buf, x, area.bottom() - 2, status, width, Style::new().fg(WARN));
                } else {
                    put(buf, x, area.bottom() - 2, phone, width, dim);
                }
                "Space play/pause   ←/→ skip   +/- phone volume   r reconnect   q quit"
            } else {
                message(buf, status, muted);
                put(buf, x, area.bottom() - 2, phone, width, dim);
                "r reconnect   q quit"
            }
        }
    };
    put(buf, x, area.bottom() - 1, notice.unwrap_or(hints), width, if notice.is_some() { Style::new().fg(WARN) } else { muted });
}

fn now_playing(buf: &mut Buffer, area: Rect, track: &Track) {
    let heading = Style::new().add_modifier(Modifier::BOLD);
    let muted = Style::new().fg(MUTED);
    let title = if track.album.is_empty() { track.label() } else { &track.album };
    let mut y = area.y + (area.height.saturating_sub(6)) / 3;
    put(buf, area.x, y, title, area.width, heading);
    y += 1;
    if !track.artist.is_empty() && area.height >= 5 {
        put(buf, area.x, y, &track.artist, area.width, muted);
        y += 1;
    }
    if !track.title.is_empty() && track.title != title {
        put(buf, area.x, y, &track.title, area.width, muted);
        y += 1;
    }
    if area.height >= 7 {
        y += 1;
    }
    let state = if track.playing() { format!("Playing  {}x", track.rate) } else { "Paused".into() };
    let end = if let Some(volume) = track.volume {
        put_right(buf, area.right(), y, &format!("Vol {volume}%"), area.x + 12, muted)
    } else {
        area.right()
    };
    put(buf, area.x, y, &state, end.saturating_sub(area.x), Style::new().fg(ACCENT));
    progress(buf, Rect::new(area.x - 1, y + 1, area.width + 2, 1), track.position(Instant::now()), track.duration, false);
}
