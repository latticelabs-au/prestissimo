//! The Audiobooks screen, in the player's look (prestissimo_inproc::look). Only the visible rows of
//! a list are drawn.

use crate::{chapter_at, Audiobooks, Row, Screen, State};
use prestissimo_audiobookshelf::{BookSummary, Progress};
use prestissimo_inproc::look::{clock, hline, progress, put, put_right, ACCENT, DIM, MUTED, SELECTED_BG, WARN};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

pub(crate) fn draw(buf: &mut Buffer, area: Rect, app: &Audiobooks) {
    if area.width < 10 || area.height < 6 {
        return;
    }
    let muted = Style::new().fg(MUTED);
    let x = area.x + 1;
    let width = area.width - 2;
    // The player's top row above names the mode; this one says whose library it is.
    if let Some((server, user)) = &app.account {
        let host = server.split("://").nth(1).unwrap_or(server);
        put_right(buf, area.right() - 1, area.y, &format!("{user} · {host}"), x, muted);
    }
    hline(buf, area.x, area.y + 1, area.width, "─", Style::new().fg(DIM));
    let now_rows = if app.now.is_some() { 2 } else { 0 };
    let body = Rect::new(x, area.y + 2, width, area.height.saturating_sub(3 + now_rows));
    match app.screen {
        Screen::Starting => {
            put(buf, x, body.y, "Signing in...", width, muted);
        }
        Screen::SignIn => sign_in(buf, body, app),
        Screen::Library => library(buf, body, app),
        Screen::Book => book_page(buf, body, app),
    }
    if app.now.is_some() {
        now_playing(buf, Rect::new(area.x, area.bottom() - 3, area.width, 2), app);
    }
    // `0` names the mode it moves to.
    let next = &app.next_mode;
    let hints = match app.screen {
        Screen::SignIn => format!("Tab next field   Enter sign in   Alt+0 {next}"),
        Screen::Library if app.shelf.search.is_some() => format!("type to search   ↑/↓ choose   Enter open   Esc clear   Alt+0 {next}"),
        Screen::Library if app.now.is_some() => format!("Enter open   P play   Space pause   ←/→ 15 s / 30 s   n/p chapter   [ ] speed   / search   0 {next}"),
        Screen::Library => format!("Enter open   P play   / search   r refresh   X sign out   0 {next}"),
        Screen::Book => "Enter play from chapter   P resume   D download   Space pause   [ ] speed   Esc library".to_string(),
        Screen::Starting => format!("0 {next}"),
    };
    let hints = hints.as_str();
    let (line, style) = match (&app.notice, app.confirm_sign_out) {
        (_, true) => ("Sign out of Audiobookshelf? y signs out, any other key keeps you signed in.", Style::new().fg(WARN)),
        _ if app.confirm_remove.is_some() => ("Remove this book's download from this PC? y removes it, any other key keeps it.", Style::new().fg(WARN)),
        (Some(notice), _) => (notice.as_str(), Style::new().fg(WARN)),
        _ => (hints, muted),
    };
    put(buf, x, area.bottom() - 1, line, width, style);
}

fn sign_in(buf: &mut Buffer, body: Rect, app: &Audiobooks) {
    let form = &app.form;
    let muted = Style::new().fg(MUTED);
    put(buf, body.x, body.y, "Sign in to Audiobookshelf", body.width, Style::new().add_modifier(Modifier::BOLD));
    let labels = ["Server", "Username", "Password"];
    let placeholders = ["https://audiobooks.example.com", "", ""];
    for (i, label) in labels.iter().enumerate() {
        let y = body.y + 2 + i as u16;
        if y >= body.bottom() {
            return;
        }
        let focused = form.focus == i;
        put(buf, body.x, y, label, 10, if focused { Style::new().fg(ACCENT) } else { muted });
        let value = if i == 2 { "•".repeat(form.fields[2].chars().count()) } else { form.fields[i].clone() };
        let field_x = body.x + 11;
        let field_w = body.width.saturating_sub(12);
        if focused {
            buf.set_style(Rect::new(field_x, y, field_w, 1), Style::new().bg(SELECTED_BG));
        }
        if value.is_empty() {
            put(buf, field_x, y, placeholders[i], field_w, Style::new().fg(DIM));
        } else {
            // The end of a long value stays in view, where typing happens.
            let shown: String = value.chars().rev().take(field_w.saturating_sub(1) as usize).collect::<Vec<_>>().into_iter().rev().collect();
            let end = put(buf, field_x, y, &shown, field_w, Style::new());
            if focused {
                put(buf, end, y, "▏", 1, Style::new().fg(ACCENT));
            }
        }
    }
    let y = body.y + 6;
    if y < body.bottom() {
        if form.busy {
            put(buf, body.x, y, "Signing in...", body.width, muted);
        } else if let Some(message) = &form.message {
            put(buf, body.x, y, message, body.width, Style::new().fg(WARN));
        } else {
            put(buf, body.x, y, "Prestissimo keeps you signed in; your password is never stored.", body.width, muted);
        }
    }
}

fn library(buf: &mut Buffer, body: Rect, app: &Audiobooks) {
    let shelf = &app.shelf;
    let muted = Style::new().fg(MUTED);
    let mut list = body;
    if let Some(query) = &shelf.search {
        put(buf, body.x, body.y, "/", 1, Style::new().fg(ACCENT));
        let end = put(buf, body.x + 2, body.y, query, body.width.saturating_sub(3), Style::new());
        put(buf, end, body.y, "▏", 1, Style::new().fg(ACCENT));
        put_right(buf, body.right(), body.y, &format!("{} found", shelf.rows.len()), end + 2, muted);
        list = Rect::new(body.x, body.y + 1, body.width, body.height.saturating_sub(1));
    }
    if !shelf.loaded {
        put(buf, list.x, list.y, "Loading your books...", list.width, muted);
        return;
    }
    if shelf.rows.is_empty() {
        put(buf, list.x, list.y, "No books here.", list.width, muted);
        return;
    }
    let height = list.height as usize;
    let top = (shelf.cursor + 1).saturating_sub(height);
    for (n, row) in shelf.rows.iter().enumerate().skip(top).take(height) {
        let y = list.y + (n - top) as u16;
        match *row {
            Row::Heading(title) => {
                put(buf, list.x, y, title, list.width, Style::new().fg(MUTED).add_modifier(Modifier::BOLD));
            }
            Row::Continuing(_) | Row::Book(_) => {
                let Some(book) = shelf.book_of(*row) else { continue };
                book_row(buf, Rect::new(list.x, y, list.width, 1), book, shelf.places.get(&book.id), download_mark(app, &book.id).as_deref(), n == shelf.cursor);
            }
        }
    }
}

/// A book's download as a short mark: ↓ when downloaded, its percent while downloading.
fn download_mark(app: &Audiobooks, id: &str) -> Option<String> {
    let d = &app.downloads;
    if d.done.contains(id) {
        Some("↓".into())
    } else if let Some((_, done, total)) = d.active.as_ref().filter(|(a, _, _)| a == id) {
        Some(format!("↓ {}%", percent(*done, *total)))
    } else if d.waiting.iter().any(|w| w == id) {
        Some("↓ waiting".into())
    } else if d.partial.contains_key(id) {
        Some("↓ stopped".into())
    } else {
        None
    }
}

fn percent(done: u64, total: u64) -> u64 {
    if total == 0 {
        0
    } else {
        (done.saturating_mul(100) / total).min(100)
    }
}

fn book_row(buf: &mut Buffer, r: Rect, book: &BookSummary, place: Option<&Progress>, mark: Option<&str>, selected: bool) {
    if selected {
        buf.set_style(r, Style::new().bg(SELECTED_BG));
        put(buf, r.x, r.y, "›", 1, Style::new().fg(ACCENT));
    }
    let mut status = match place {
        Some(p) if p.is_finished => "finished".to_owned(),
        Some(p) if p.current_time > 0.0 => format!("{} left", hours((p.duration.max(book.duration) - p.current_time).max(0.0))),
        _ => hours(book.duration),
    };
    if let Some(mark) = mark {
        status = format!("{mark}  {status}");
    }
    let right = put_right(buf, r.right(), r.y, &status, r.x + 20, Style::new().fg(if place.is_some_and(|p| !p.is_finished && p.current_time > 0.0) { ACCENT } else { MUTED }));
    let room = |x: u16| right.saturating_sub(x + 2);
    let started = place.is_some_and(|p| p.current_time > 0.0 && !p.is_finished);
    let mut x = put(buf, r.x + 2, r.y, &book.title, room(r.x + 2), if started { Style::new().add_modifier(Modifier::BOLD) } else { Style::new() });
    if !book.authors.is_empty() {
        x = put(buf, x, r.y, " · ", room(x), Style::new().fg(DIM));
        put(buf, x, r.y, &book.authors.join(", "), room(x), Style::new().fg(MUTED));
    }
}

fn book_page(buf: &mut Buffer, body: Rect, app: &Audiobooks) {
    let muted = Style::new().fg(MUTED);
    let Some(page) = &app.page else { return };
    let Some(book) = &page.book else {
        put(buf, body.x, body.y, "Opening the book...", body.width, muted);
        return;
    };
    let s = &book.summary;
    put(buf, body.x, body.y, &s.title, body.width, Style::new().add_modifier(Modifier::BOLD));
    let mut line = s.authors.join(", ");
    if !s.narrators.is_empty() {
        line.push_str(&format!(" · read by {}", s.narrators.join(", ")));
    }
    if let Some(series) = s.series.first() {
        line.push_str(&format!(" · {}{}", series.name, series.sequence.as_deref().map(|q| format!(" #{q}")).unwrap_or_default()));
    }
    put(buf, body.x, body.y + 1, &line, body.width, muted);
    let playing_here = app.now.as_ref().filter(|n| n.book_id == s.id);
    let place = playing_here.map(|n| n.position).or(book.progress.as_ref().map(|p| p.current_time)).unwrap_or(0.0);
    let finished = book.progress.as_ref().is_some_and(|p| p.is_finished) && playing_here.is_none();
    let current = chapter_at(&book.chapters, place).and_then(|c| book.chapters.iter().position(|x| x.id == c.id && x.start == c.start));
    let state = if finished {
        "Finished.".to_owned()
    } else if place > 0.0 {
        let chapter = current.map(|i| format!("Chapter {} of {}, ", i + 1, book.chapters.len())).unwrap_or_default();
        format!("{chapter}{} left of {}", hours((s.duration - place).max(0.0)), hours(s.duration))
    } else {
        format!("{} · {} chapters", hours(s.duration), book.chapters.len())
    };
    put(buf, body.x, body.y + 2, &state, body.width, Style::new().fg(ACCENT));
    let size: u64 = book.audio_files.iter().map(|f| f.size).sum();
    let d = &app.downloads;
    let line = if d.done.contains(&s.id) {
        "Downloaded: plays from this PC. D removes the download.".to_owned()
    } else if let Some((_, done, total)) = d.active.as_ref().filter(|(a, _, _)| *a == s.id) {
        format!("Downloading {}% ({} of {}). D stops.", percent(*done, *total), megabytes(*done), megabytes((*total).max(size)))
    } else if d.waiting.contains(&s.id) {
        "Waiting to download. D cancels.".to_owned()
    } else if let Some(here) = d.partial.get(&s.id) {
        format!("Download stopped with {} of {} here. D carries on, Delete removes it.", megabytes(*here), megabytes(size.max(*here)))
    } else {
        format!("D downloads it ({}) so it opens at once and plays from this PC.", megabytes(size))
    };
    put(buf, body.x, body.y + 3, &line, body.width, muted);
    let list = Rect::new(body.x, body.y + 5, body.width, body.height.saturating_sub(5));
    let height = list.height as usize;
    if height == 0 {
        return;
    }
    let top = (page.cursor + 1).saturating_sub(height);
    for (n, chapter) in book.chapters.iter().enumerate().skip(top).take(height) {
        let y = list.y + (n - top) as u16;
        let r = Rect::new(list.x, y, list.width, 1);
        if n == page.cursor {
            buf.set_style(r, Style::new().bg(SELECTED_BG));
            put(buf, r.x, y, "›", 1, Style::new().fg(ACCENT));
        }
        if Some(n) == current {
            put(buf, r.x + 2, y, "▶", 1, Style::new().fg(ACCENT));
        }
        let length = clock(chapter.end - chapter.start);
        let right = put_right(buf, r.right(), y, length.as_str(), r.x + 6, muted);
        put(buf, r.x + 4, y, &chapter.title, right.saturating_sub(r.x + 6), Style::new());
    }
}

/// The book that plays: its chapter and book on one row, the chapter's progress on the next.
fn now_playing(buf: &mut Buffer, r: Rect, app: &Audiobooks) {
    let Some(now) = &app.now else { return };
    let muted = Style::new().fg(MUTED);
    let accent = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let symbol = match now.state {
        State::Playing => "▶",
        State::Paused => "❚❚",
        State::Opening => "…",
    };
    let right = put_right(buf, r.right(), r.y, &format!("{:.1}x  vol {}% ", now.speed, now.volume), r.x, muted);
    let room = |x: u16| right.saturating_sub(x + 2);
    let mut x = put(buf, r.x + 1, r.y, symbol, 2, accent) + 1;
    let chapter = chapter_at(&now.chapters, now.position);
    if let Some(c) = chapter {
        x = put(buf, x, r.y, &c.title, room(x), Style::new().add_modifier(Modifier::BOLD));
        x = put(buf, x, r.y, " · ", room(x), Style::new().fg(DIM));
    }
    put(buf, x, r.y, &now.title, room(x), if chapter.is_some() { muted } else { Style::new().add_modifier(Modifier::BOLD) });
    let (start, length) = chapter.map_or((0.0, now.duration), |c| (c.start, c.end - c.start));
    if now.state == State::Opening {
        put(buf, r.x + 1, r.y + 1, "Opening the book...", r.width.saturating_sub(2), muted);
    } else {
        progress(buf, Rect::new(r.x, r.y + 1, r.width, 1), now.position - start, length, false);
    }
}

/// A size as "713 MB" or "1.4 GB".
fn megabytes(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.0;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else {
        format!("{mb:.0} MB")
    }
}

/// A length as "57 h 27 min", "45 min" or "30 s".
pub(crate) fn hours(seconds: f64) -> String {
    let s = if seconds.is_finite() { seconds.max(0.0) as u64 } else { 0 };
    match (s / 3600, s / 60 % 60) {
        (0, 0) => format!("{s} s"),
        (0, m) => format!("{m} min"),
        (h, m) => format!("{h} h {m} min"),
    }
}
