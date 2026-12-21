//! Drawing. One pass straight into the frame buffer per redraw, touching only the visible rows of
//! any list (a 50,000-song library draws the same 50-odd rows as a 50-song one), with no heap
//! formatting per row.
//!
//! Layout, top to bottom: tabs, title or search box, column headings, the list (with the lyrics
//! pane on its right when shown), a rule, now playing, progress, status.

use crate::app::{blocks_ui, playable, source, App, Cursor, PlayState, View};
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use prestissimo_apple::Song;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::Frame;
use std::fmt::Write as _;
// The player's look, shared with plugins (and so with the child modules here).
use crate::look::{clock, hline, put, put_right, width, StackStr, ACCENT, DIM, MUTED, SELECTED_BG, WARN};

/// The actions menu's boxes and the Favourite hearts (PARITY ACTIONS track): a child module, so
/// it draws with the helpers here.
#[path = "actions_ui.rs"]
mod actions_ui;

/// Apple Music's pages of shelves and the sidebar (PARITY UI track): a child module, so it draws
/// with the helpers here.
#[path = "pages_ui.rs"]
mod pages_ui;

/// The search view: its box and its sections (SEARCH track): a child module, so it draws with the
/// helpers here.
#[path = "search_ui.rs"]
mod search_ui;

/// Settings and the keys overlay (SETTINGS track): a child module, so it draws with the helpers
/// here.
#[path = "settings_ui.rs"]
mod settings_ui;

/// The play bar, one for every mode: a child module, so it draws with the helpers here.
#[path = "playbar.rs"]
mod playbar;

/// Tabs, title or search box, column headings.
pub const HEADER_ROWS: u16 = 3;
/// Rule, now playing, progress, status.
pub const FOOTER_ROWS: u16 = 4;

/// List rows visible in a terminal this tall.
pub fn list_rows(height: u16) -> usize {
    height.saturating_sub(HEADER_ROWS + FOOTER_ROWS) as usize
}

pub fn render<C: Catalog, E: EngineLink>(frame: &mut Frame, app: &App<C, E>) {
    let area = frame.area();
    if let Some(at) = draw(frame.buffer_mut(), area, app) {
        frame.set_cursor_position(at);
    }
}

/// Draws everything into `buf`; returns where the text cursor goes (in the focused search box).
pub fn draw<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>) -> Option<Position> {
    if area.width == 0 || area.height == 0 {
        // Nothing fits, not even the hint (some terminals report 0 rows while resizing).
        return None;
    }
    if area.width < 24 || area.height < HEADER_ROWS + FOOTER_ROWS + 1 {
        put(buf, area.x, area.y, "prestissimo: enlarge the window", area.width, Style::new().fg(ACCENT));
        return None;
    }
    // A plugin's mode: its own content area, between the player's top row and the play bar, which
    // are the player's as in every mode (see crate::app's plugins). Settings and the keys list
    // open over it from every mode.
    if let Some(plugin) = app.open_plugin_screen() {
        mode_row(buf, Rect::new(area.x, area.y, area.width, 1), app);
        let content = Rect::new(area.x, area.y + 1, area.width, area.height - 1 - FOOTER_ROWS);
        if app.settings_open() {
            settings_ui::title(buf, Rect { height: 1, ..content }, app);
            settings_ui::body(buf, Rect { y: content.y + 1, height: content.height - 1, ..content }, app);
        } else {
            plugin.draw(buf, content, std::time::Instant::now());
        }
        footer(buf, Rect::new(area.x, area.y + area.height - FOOTER_ROWS, area.width, FOOTER_ROWS), app);
        // The keys list, and Settings' questions, over everything.
        return settings_ui::overlay(buf, area, app).flatten();
    }
    let rows = list_rows(area.height) as u16;
    // Song rows and the now-playing bar read the Favourite hearts from this, for this frame.
    let _hearts = actions_ui::Hearts::lend(app);
    tabs(buf, Rect::new(area.x, area.y, area.width, 1), app);
    // Below the tabs: the sidebar on the left of a wide enough terminal (b turns it off), then
    // the view: its title or search box, then its list or page.
    let mut main = Rect::new(area.x, area.y + 1, area.width, rows + 2);
    if app.sidebar.shown_at(area.width) {
        let w = crate::sidebar::WIDTH.min(area.width / 2);
        pages_ui::sidebar(buf, Rect { width: w, ..main }, app);
        main = Rect { x: main.x + w, width: main.width - w, ..main };
    }
    let page = app.shown_page();
    let cursor = match page {
        // Settings covers the view while open (see [`settings_ui`]).
        _ if app.settings_open() => {
            settings_ui::title(buf, Rect { height: 1, ..main }, app);
            None
        }
        Some(p) => {
            pages_ui::title(buf, Rect { height: 1, ..main }, app, p);
            None
        }
        None => title(buf, Rect { height: 1, ..main }, app),
    };
    let body = Rect { y: main.y + 1, height: rows + 1, ..main };
    if app.show_lyrics && !app.settings_open() {
        if body.width >= 70 {
            let lw = body.width * 2 / 5;
            content(buf, Rect { width: body.width - lw, ..body }, app);
            lyrics(buf, Rect { x: body.x + body.width - lw, width: lw, ..body }, app);
        } else {
            lyrics(buf, body, app);
        }
    } else {
        content(buf, body, app);
    }
    footer(buf, Rect::new(area.x, area.y + area.height - FOOTER_ROWS, area.width, FOOTER_ROWS), app);
    // An open actions menu or dialog goes over everything (and has the text cursor, if any).
    if let Some(at) = actions_ui::overlay(buf, area, app) {
        return at;
    }
    // So do the keys overlay and Settings' questions.
    if let Some(at) = settings_ui::overlay(buf, area, app) {
        return at;
    }
    cursor
}

// ---- small helpers ----

fn thousands(n: usize) -> StackStr {
    let mut digits = StackStr::new();
    let _ = write!(digits, "{n}");
    let d = digits.as_str();
    let mut s = StackStr::new();
    for (i, c) in d.char_indices() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            let _ = s.write_char(',');
        }
        let _ = s.write_char(c);
    }
    s
}

fn centered(buf: &mut Buffer, area: Rect, text: &str, style: Style) {
    if area.height == 0 {
        return;
    }
    let w = (width(text) as u16).min(area.width);
    let x = area.x + (area.width - w) / 2;
    put(buf, x, area.y + area.height / 3, text, area.width, style);
}

fn state_symbol(state: PlayState) -> &'static str {
    match state {
        PlayState::Playing => "▶",
        PlayState::Paused => "‖",
        PlayState::Loading => "…",
        PlayState::Stopped => "■",
    }
}

// ---- header ----

const BRAND: &str = " prestissimo ";

fn brand(buf: &mut Buffer, r: Rect) -> u16 {
    put(buf, r.x, r.y, BRAND, r.width, Style::new().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD)) + 1
}

/// The top row in a plugin's mode: the player's brand and the mode label.
fn mode_row<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>) {
    let label = mode_label_width(app, false);
    let x = if width(BRAND) as u16 + 2 + label <= r.width { brand(buf, r) } else { r.x };
    mode_label(buf, x, r.right(), r.y, app);
}

/// The modes, in order: Apple Music (None), then each plugin with a mode.
fn modes<'a, C: Catalog, E: EngineLink>(app: &'a App<C, E>) -> impl Iterator<Item = (Option<usize>, &'a str)> + 'a {
    std::iter::once((None, "Apple Music")).chain(app.plugin_modes().map(|(i, t)| (Some(i), t)))
}

/// The width of the mode label (0 without plugins); `short` leaves out the mode on screen.
fn mode_label_width<C: Catalog, E: EngineLink>(app: &App<C, E>, short: bool) -> u16 {
    if !app.has_modes() {
        return 0;
    }
    let next = app.mode_after();
    let shown = modes(app).filter(|(m, _)| !short || *m != app.plugin);
    let (mut w, mut n) = (0u16, 0u16);
    for (m, title) in shown {
        w += width(title) as u16 + if m == next { 2 } else { 0 } + if app.mode_heard(m) { 2 } else { 0 };
        n += 1;
    }
    w + 3 * n.saturating_sub(1)
}

/// The mode label at the right end of the top row, the player's own in every mode: Apple Music
/// and each plugin, the one on screen lit, the one `0` moves to with its key, and ▶ after the one
/// heard. The mode on screen is left out when the whole label does not fit after `left`, and the
/// label altogether when even that does not.
fn mode_label<C: Catalog, E: EngineLink>(buf: &mut Buffer, left: u16, right: u16, y: u16, app: &App<C, E>) {
    let room = right.saturating_sub(left + 1);
    let short = match (mode_label_width(app, false), mode_label_width(app, true)) {
        (0, _) => return,
        (w, _) if w <= room => false,
        (_, w) if w <= room => true,
        _ => return,
    };
    let next = app.mode_after();
    let mut x = right.saturating_sub(mode_label_width(app, short) + 1);
    let mut first = true;
    for (m, title) in modes(app).filter(|(m, _)| !short || *m != app.plugin) {
        if !first {
            x = put(buf, x, y, " · ", 3, Style::new().fg(DIM));
        }
        first = false;
        let style = if m == app.plugin { Style::new().fg(ACCENT).add_modifier(Modifier::BOLD) } else { Style::new().fg(MUTED) };
        if m == next {
            x = put(buf, x, y, "0 ", 2, style);
        }
        x = put(buf, x, y, title, right.saturating_sub(x), style);
        if app.mode_heard(m) {
            x = put(buf, x, y, " ▶", 2, Style::new().fg(ACCENT));
        }
    }
}

fn tabs<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>) {
    // Each tab is "N Title" with a space each side; the name goes first when everything fits
    // (with the mode label at the right end), and on a narrow terminal the tabs close up to one
    // space apart.
    let labels: u16 = View::ALL.iter().map(|v| 2 + width(v.title()) as u16).sum();
    let n = View::ALL.len() as u16;
    let modes = mode_label_width(app, false);
    let modes = if modes > 0 { modes + 2 } else { 0 };
    let (brand_shown, trail) = if width(BRAND) as u16 + 1 + labels + 2 * n + modes <= r.width {
        (true, 1)
    } else if labels + 2 * n <= r.width {
        (false, 1)
    } else {
        (false, 0)
    };
    let mut x = r.x;
    if brand_shown {
        x = brand(buf, r);
    }
    for (i, v) in View::ALL.iter().enumerate() {
        let style = if *v == app.view {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::new().fg(MUTED)
        };
        let mut label = StackStr::new();
        let _ = write!(label, "{} {}", i + 1, v.title());
        x = put(buf, x + 1, r.y, label.as_str(), r.right().saturating_sub(x + 1), style) + trail;
    }
    mode_label(buf, x, r.right(), r.y, app);
}

/// The view's list, or the page shown (see [`pages_ui`]).
fn content<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>) {
    if app.settings_open() {
        settings_ui::body(buf, area, app);
        return;
    }
    match app.shown_page() {
        Some(p) => pages_ui::body(buf, area, app, p),
        None => list(buf, area, app),
    }
}

fn title<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>) -> Option<Position> {
    let heading = Style::new().add_modifier(Modifier::BOLD);
    let muted = Style::new().fg(MUTED);
    let count_line = |buf: &mut Buffer, name: &str, n: usize, unit: &str| {
        let x = put(buf, r.x + 1, r.y, name, r.width, heading);
        let mut s = StackStr::new();
        let _ = write!(s, "  {} {unit}", thousands(n).as_str());
        put(buf, x, r.y, s.as_str(), r.right().saturating_sub(x), muted);
    };
    match app.view {
        View::Search => search_ui::title(buf, r, app),
        View::Songs => {
            count_line(buf, "Songs", app.songs.total, "songs");
            None
        }
        View::Albums => {
            match &app.albums.open {
                Some(o) => {
                    let mut x = put(buf, r.x + 1, r.y, "Albums › ", r.width, muted);
                    x = put(buf, x, r.y, &o.item.name, r.right().saturating_sub(x), heading);
                    x = put(buf, x, r.y, " · ", r.right().saturating_sub(x), muted);
                    put(buf, x, r.y, &o.item.artist, r.right().saturating_sub(x), muted);
                }
                None => count_line(buf, "Albums", app.albums.items.len(), "albums"),
            }
            None
        }
        View::Playlists => {
            match &app.playlists.open {
                Some(o) => {
                    let x = put(buf, r.x + 1, r.y, "Playlists › ", r.width, muted);
                    let x = put(buf, x, r.y, &o.item.name, r.right().saturating_sub(x), heading);
                    let mut s = StackStr::new();
                    let _ = write!(s, "  {} songs", thousands(o.songs.len()).as_str());
                    put(buf, x, r.y, s.as_str(), r.right().saturating_sub(x), muted);
                }
                None => count_line(buf, "Playlists", app.playlists.items.len(), "playlists"),
            }
            None
        }
        View::Queue => {
            count_line(buf, "Queue", app.queue.len(), "songs");
            None
        }
        // A page view's page draws its own title (see [`pages_ui`]); this only shows before it
        // exists.
        View::Home | View::New | View::Radio | View::RecentlyAdded | View::MadeForYou | View::Artists => {
            put(buf, r.x + 1, r.y, app.view.title(), r.width.saturating_sub(1), heading);
            None
        }
    }
}

// ---- lists ----

/// Where each column of a song row starts and how wide it is.
struct SongCols {
    title: (u16, u16),
    artist: (u16, u16),
    album: (u16, u16),
    time_right: u16,
}

const MARK_W: u16 = 3;
const TIME_W: u16 = 8;

fn song_cols(x: u16, w: u16) -> SongCols {
    let avail = w.saturating_sub(MARK_W + TIME_W);
    let (t, a, b) = if w >= 80 {
        let t = avail * 2 / 5;
        let a = avail * 3 / 10;
        (t, a, avail - t - a)
    } else if w >= 50 {
        let t = avail * 3 / 5;
        (t, avail - t, 0)
    } else {
        (avail, 0, 0)
    };
    let tx = x + MARK_W;
    SongCols { title: (tx, t), artist: (tx + t, a), album: (tx + t + a, b), time_right: x + w - 2 }
}

/// Which row is the current song: by catalogue id in library lists, by slot in the queue.
#[derive(Clone, Copy)]
enum Current<'a> {
    Id(Option<&'a str>),
    Slot(Option<usize>),
}

fn list<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>) {
    let head = Rect { height: 1, ..area };
    let rows = Rect { y: area.y + 1, height: area.height - 1, ..area };
    let current_id = app.queue.current().and_then(|s| s.catalog_id.as_deref());
    let by_id = Current::Id(current_id);
    let state = app.player.state;
    match app.view {
        View::Search => search_ui::list(buf, area, app, by_id, state),
        View::Songs => {
            song_headings(buf, head);
            let s = &app.songs;
            if s.total == 0 {
                centered(buf, rows, "Your library is empty", Style::new().fg(DIM));
            } else {
                song_rows(buf, rows, s.total, s.cursor, |i| s.row(i), by_id, state);
            }
        }
        View::Albums => match &app.albums.open {
            Some(o) => opened_rows(buf, area, o.songs.len(), o.cursor, |i| o.song(i), by_id, state),
            None => {
                let c = &app.albums;
                collection_rows(buf, head, rows, ("Album", "Artist", "Year"), c.items.len(), c.cursor, |i| {
                    let a = &c.items[i];
                    (a.name.as_str(), a.artist.as_str(), a.year.map(u32::from), a.track_count)
                });
            }
        },
        View::Playlists => match &app.playlists.open {
            Some(o) => opened_rows(buf, area, o.songs.len(), o.cursor, |i| o.song(i), by_id, state),
            None => {
                let c = &app.playlists;
                collection_rows(buf, head, rows, ("Playlist", "Curator", ""), c.items.len(), c.cursor, |i| {
                    let p = &c.items[i];
                    let by = p.curator.as_deref().or(p.description.as_deref()).unwrap_or("");
                    (p.name.as_str(), by, None, p.track_count)
                });
            }
        },
        View::Queue => {
            song_headings(buf, head);
            let q = &app.queue;
            if q.is_empty() {
                centered(buf, rows, "The queue is empty: Enter plays a list, a adds a song", Style::new().fg(DIM));
            } else {
                queue_rows(buf, rows, q, app.queue_cursor, state, app.autoplay_on());
            }
        }
        // A page view shows its page (see [`content`]).
        View::Home | View::New | View::Radio | View::RecentlyAdded | View::MadeForYou | View::Artists => {
            centered(buf, rows, "Loading...", Style::new().fg(DIM));
        }
    }
}

fn song_headings(buf: &mut Buffer, r: Rect) {
    let style = Style::new().fg(DIM).add_modifier(Modifier::BOLD);
    let c = song_cols(r.x, r.width);
    put(buf, c.title.0, r.y, "Title", c.title.1, style);
    put(buf, c.artist.0, r.y, "Artist", c.artist.1, style);
    put(buf, c.album.0, r.y, "Album", c.album.1, style);
    put_right(buf, c.time_right, r.y, "Time", r.x, style);
}

fn scrollbar(buf: &mut Buffer, r: Rect, len: usize, top: usize) {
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

fn song_rows<'a>(
    buf: &mut Buffer,
    r: Rect,
    len: usize,
    cursor: Cursor,
    get: impl Fn(usize) -> Option<&'a Song>,
    current: Current<'_>,
    state: PlayState,
) {
    let c = song_cols(r.x, r.width);
    let end = cursor.top.saturating_add(r.height as usize).min(len);
    for (row, i) in (cursor.top..end).enumerate() {
        let y = r.y + row as u16;
        if i == cursor.selected {
            buf.set_style(Rect::new(r.x, y, r.width, 1), Style::new().bg(SELECTED_BG));
        }
        let song = get(i);
        let mark = song.filter(|s| is_current(s, i, current, state)).map(|_| state);
        song_row(buf, &c, r.x, y, song, mark);
    }
    scrollbar(buf, r, len, cursor.top);
}

/// Whether the song on row `i` is the one playing (or paused, or loading).
fn is_current(song: &Song, i: usize, current: Current<'_>, state: PlayState) -> bool {
    state != PlayState::Stopped
        && match current {
            Current::Id(id) => id.is_some() && song.catalog_id.as_deref() == id,
            Current::Slot(pos) => pos == Some(i),
        }
}

/// One song row at `y`; `mark` is the play state when it is the current song. A row not loaded
/// yet shows an ellipsis.
fn song_row(buf: &mut Buffer, c: &SongCols, x: u16, y: u16, song: Option<&Song>, mark: Option<PlayState>) {
    let Some(song) = song else {
        put(buf, c.title.0, y, "…", c.title.1, Style::new().fg(DIM));
        return;
    };
    let (main, side) = if !playable(song) {
        (Style::new().fg(DIM), Style::new().fg(DIM))
    } else if mark.is_some() {
        (Style::new().fg(ACCENT).add_modifier(Modifier::BOLD), Style::new().fg(ACCENT))
    } else {
        (Style::new(), Style::new().fg(MUTED))
    };
    if let Some(state) = mark {
        put(buf, x + 1, y, state_symbol(state), 1, main);
    }
    put(buf, c.title.0, y, &song.name, c.title.1.saturating_sub(1), main);
    put(buf, c.artist.0, y, &song.artist, c.artist.1.saturating_sub(1), side);
    put(buf, c.album.0, y, &song.album, c.album.1.saturating_sub(1), side);
    let time_x = put_right(buf, c.time_right, y, clock(song.duration_ms as f64 / 1000.0).as_str(), x, side);
    // A Favourite: a heart before its time.
    if actions_ui::loved(song) {
        put(buf, time_x.saturating_sub(2).max(x), y, actions_ui::HEART, 1, Style::new().fg(ACCENT));
    }
}

type CollectionRow<'a> = (&'a str, &'a str, Option<u32>, Option<u32>);

fn collection_rows<'a>(
    buf: &mut Buffer,
    head: Rect,
    r: Rect,
    titles: (&str, &str, &str),
    len: usize,
    cursor: Cursor,
    get: impl Fn(usize) -> CollectionRow<'a>,
) {
    if len == 0 {
        centered(buf, r, "Nothing here yet", Style::new().fg(DIM));
        return;
    }
    let num_w = 8u16;
    let year_w = if titles.2.is_empty() { 0 } else { 6u16 };
    let avail = r.width.saturating_sub(MARK_W + num_w + year_w);
    let name_w = if r.width >= 50 { avail * 11 / 20 } else { avail };
    let by_w = avail - name_w;
    let (nx, bx, yx) = (r.x + MARK_W, r.x + MARK_W + name_w, r.x + MARK_W + name_w + by_w);
    let right = r.x + r.width - 2;
    let hs = Style::new().fg(DIM).add_modifier(Modifier::BOLD);
    put(buf, nx, head.y, titles.0, name_w, hs);
    put(buf, bx, head.y, titles.1, by_w, hs);
    put(buf, yx, head.y, titles.2, year_w, hs);
    put_right(buf, right, head.y, "Songs", r.x, hs);
    let end = cursor.top.saturating_add(r.height as usize).min(len);
    for (row, i) in (cursor.top..end).enumerate() {
        let y = r.y + row as u16;
        if i == cursor.selected {
            buf.set_style(Rect::new(r.x, y, r.width, 1), Style::new().bg(SELECTED_BG));
        }
        let (name, by, year, count) = get(i);
        put(buf, nx, y, name, name_w.saturating_sub(1), Style::new());
        put(buf, bx, y, by, by_w.saturating_sub(1), Style::new().fg(MUTED));
        if let Some(year) = year {
            let mut s = StackStr::new();
            let _ = write!(s, "{year}");
            put(buf, yx, y, s.as_str(), year_w, Style::new().fg(MUTED));
        }
        if let Some(n) = count {
            put_right(buf, right, y, thousands(n as usize).as_str(), r.x, Style::new().fg(MUTED));
        }
    }
    scrollbar(buf, r, len, cursor.top);
}

/// The action line of an opened album or playlist.
pub const ACTIONS: &str = "▶ Play (P)   ⤮ Shuffle (S)";

/// An opened album or playlist in `area` (the list's area, headings row included): its action
/// line ([`ACTIONS`], the keys `P` and `S`), the column headings, then its songs, which get
/// [`crate::app::ACTION_ROWS`] fewer rows than other lists. Any opened list draws through here
/// (an album opened from the search view too).
fn opened_rows<'a>(
    buf: &mut Buffer,
    area: Rect,
    len: usize,
    cursor: Cursor,
    get: impl Fn(usize) -> Option<&'a Song>,
    current: Current<'_>,
    state: PlayState,
) {
    if area.height == 0 {
        return;
    }
    let c = song_cols(area.x, area.width);
    put(buf, c.title.0, area.y, ACTIONS, area.right().saturating_sub(c.title.0 + 1), Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
    let below = area.height - 1;
    let head = Rect { y: area.y + 1, height: below.min(1), ..area };
    if head.height == 0 {
        return;
    }
    song_headings(buf, head);
    let rows = Rect { y: area.y + 2, height: below - 1, ..area };
    song_rows(buf, rows, len, showing(cursor, rows.height as usize), get, current, state);
}

/// `cursor` with its first row moved, if need be, so the selected row is among `rows` visible
/// ones (a list given fewer rows than its cursor was fitted to still shows its selection).
fn showing(cursor: Cursor, rows: usize) -> Cursor {
    let mut c = cursor;
    if rows > 0 && c.selected >= c.top + rows {
        c.top = c.selected + 1 - rows;
    }
    c
}

/// The queue's rows: its songs in play order, with an "Autoplay" header row above the first song
/// Autoplay added. The cursor counts songs, not rows; the header shifts what is shown so the
/// selected song stays visible. Only the visible rows are touched.
fn queue_rows(buf: &mut Buffer, r: Rect, q: &crate::queue::Queue, cursor: Cursor, state: PlayState, autoplay_on: bool) {
    let current = Current::Slot(q.pos());
    let Some(h) = q.autoplay_start() else {
        song_rows(buf, r, q.len(), cursor, |i| q.get(i), current, state);
        return;
    };
    let c = song_cols(r.x, r.width);
    let height = r.height as usize;
    // Rows: songs before `h` keep their index, the header is row `h`, song `i >= h` is row `i + 1`.
    let len = q.len() + 1;
    let row_of = |i: usize| if i >= h { i + 1 } else { i };
    let selected = row_of(cursor.selected);
    let mut top = if cursor.top > h { cursor.top + 1 } else { cursor.top };
    if height > 0 && selected >= top + height {
        top = selected + 1 - height;
    }
    top = top.min(len.saturating_sub(height));
    let end = top.saturating_add(height).min(len);
    for (n, row) in (top..end).enumerate() {
        let y = r.y + n as u16;
        if row == h {
            autoplay_header(buf, Rect::new(r.x, y, r.width, 1), &c, autoplay_on);
            continue;
        }
        let i = if row > h { row - 1 } else { row };
        if row == selected {
            buf.set_style(Rect::new(r.x, y, r.width, 1), Style::new().bg(SELECTED_BG));
        }
        let song = q.get(i);
        let mark = song.filter(|s| is_current(s, i, current, state)).map(|_| state);
        song_row(buf, &c, r.x, y, song, mark);
    }
    scrollbar(buf, r, len, top);
}

/// The queue's "Autoplay" header: its title, a word on what it is, then a rule to the right edge.
fn autoplay_header(buf: &mut Buffer, r: Rect, c: &SongCols, autoplay_on: bool) {
    let right = r.right().saturating_sub(1);
    let title = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let mut x = put(buf, c.title.0, r.y, "Autoplay", right.saturating_sub(c.title.0), title);
    let note = if autoplay_on { "similar songs after your queue · o turns it off" } else { "off: o turns it on" };
    x = put(buf, x + 2, r.y, note, right.saturating_sub(x + 2), Style::new().fg(MUTED));
    if right > x + 2 {
        hline(buf, x + 1, r.y, right - x - 1, "─", Style::new().fg(DIM));
    }
}

/// The key hints in the help bar, in the order shown, each with its rank: when the line does not
/// fit, the highest rank goes first (the later of equal ranks first). `P` and `S` only while an
/// album or playlist is open.
const HINTS: [(&str, u8, bool); 20] = [
    ("/ search", 1, false),
    ("enter play", 0, false),
    ("P play all", 2, true),
    ("S shuffle all", 2, true),
    (source::SPACE_HINT, 1, false),
    (source::NEXT_PREVIOUS_HINT, 3, false),
    (source::SEEK_HINT, 6, false),
    (source::VOLUME_HINT, 5, false),
    ("a add", 4, false),
    ("A next", 6, false),
    ("s shuffle queue", 4, false),
    ("r repeat", 7, false),
    ("o autoplay", 8, false),
    ("l lyrics", 7, false),
    (". more", 4, false),
    (source::MUTE_HINT, 8, false),
    ("1-9 views", 9, false),
    ("tab sidebar", 9, false),
    ("b sidebar", 9, false),
    (source::QUIT_HINT, 3, false),
];

/// The seek hint's place in [`HINTS`]; on a shelf the arrows move along it instead, and the hint
/// says so (as wide, so the same hints fit).
const SEEK_HINT_AT: usize = 6;
const MOVE_HINT: &str = "←/→ move";

/// The help bar's text for a line `max` cells wide: the hints that fit, lowest-value ones dropped
/// first, two spaces apart.
pub fn hint_line(list_open: bool, max: usize) -> String {
    hint_line_with(list_open, false, max)
}

/// [`hint_line`], and `on_shelf` when a page's shelf is selected (the arrows move along it).
pub fn hint_line_with(list_open: bool, on_shelf: bool, max: usize) -> String {
    const GAP: usize = 2;
    let mut shown: Vec<usize> = (0..HINTS.len()).filter(|&i| list_open || !HINTS[i].2).collect();
    let total = |shown: &[usize]| shown.iter().map(|&i| width(HINTS[i].0)).sum::<usize>() + GAP * shown.len().saturating_sub(1);
    while shown.len() > 1 && total(&shown) > max {
        // The highest rank; among equals, the one furthest right.
        if let Some(k) = (0..shown.len()).max_by_key(|&k| (HINTS[shown[k]].1, k)) {
            shown.remove(k);
        }
    }
    let mut line = String::with_capacity(200);
    for (n, &i) in shown.iter().enumerate() {
        if n > 0 {
            line.push_str("  ");
        }
        line.push_str(if on_shelf && i == SEEK_HINT_AT { MOVE_HINT } else { HINTS[i].0 });
    }
    line
}

// ---- lyrics ----

fn lyrics<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>) {
    for y in area.y..area.bottom() {
        buf[(area.x, y)].set_symbol("│").set_style(Style::new().fg(DIM));
    }
    let inner = Rect::new(area.x + 2, area.y, area.width.saturating_sub(3), area.height);
    put(buf, inner.x, inner.y, "Lyrics", inner.width, Style::new().fg(DIM).add_modifier(Modifier::BOLD));
    let body = Rect { y: inner.y + 1, height: inner.height.saturating_sub(1), ..inner };
    let dim = Style::new().fg(DIM);
    let Some(l) = app.current_lyrics() else {
        let msg = if app.queue.current().is_some() { "Lyrics will appear here" } else { "Play a song to see its lyrics" };
        centered(buf, body, msg, dim);
        return;
    };
    if l.lines.is_empty() {
        centered(buf, body, "No lyrics for this song", dim);
        return;
    }
    let synced = l.lines[0].start_ms.is_some();
    let now_ms = (app.player.shown.max(0.0) * 1000.0) as u32;
    let current = synced.then(|| l.lines.partition_point(|x| x.start_ms.unwrap_or(0) <= now_ms).checked_sub(1)).flatten();
    let first = current.map_or(0, |c| c.saturating_sub(body.height as usize / 3));
    for (row, (i, line)) in l.lines.iter().enumerate().skip(first).take(body.height as usize).enumerate() {
        let style = if Some(i) == current {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else if synced {
            Style::new().fg(MUTED)
        } else {
            Style::new()
        };
        put(buf, body.x, body.y + row as u16, &line.text, body.width, style);
    }
}

// ---- footer ----

/// The footer, the same in every mode: a rule, the play bar for the mode's source, and the status
/// line.
fn footer<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>) {
    hline(buf, r.x, r.y, r.width, "─", Style::new().fg(DIM));
    let view = app.mode_view();
    playbar::draw(buf, Rect::new(r.x, r.y + 1, r.width, 2), view.as_ref(), &app.mode_marks(), app.volume);
    status_line(buf, Rect::new(r.x, r.y + 3, r.width, 1), app, view.as_ref().is_some_and(|v| v.state == PlayState::Loading));
}

/// Fits `own` (the screen's key hints) and then the player's `hints` (each with its rank) into
/// `max` cells: the highest rank goes first when they do not fit, the later of equal ranks first.
/// The screen's own hints are never dropped.
fn fit_hints(own: &str, mut hints: Vec<(&'static str, u8)>, max: usize) -> String {
    const GAP: usize = 2;
    let total = |hints: &[(&str, u8)]| {
        let items = hints.len() + usize::from(!own.is_empty());
        width(own) + hints.iter().map(|h| width(h.0)).sum::<usize>() + GAP * items.saturating_sub(1)
    };
    while !hints.is_empty() && total(&hints) > max {
        if let Some(k) = (0..hints.len()).max_by_key(|&k| (hints[k].1, k)) {
            hints.remove(k);
        }
    }
    let mut line = String::from(own);
    for h in &hints {
        if !line.is_empty() {
            line.push_str("  ");
        }
        line.push_str(h.0);
    }
    line
}

/// The status line: a question a plugin asks, a warning, the last message, or the key hints.
/// Apple Music's and every plugin's go through it, so a message shows in every mode.
fn status_line<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>, loading: bool) {
    let muted = Style::new().fg(MUTED);
    let dim = Style::new().fg(DIM);
    let p = &app.player;
    let room = r.width.saturating_sub(1);
    let question = app.open_plugin_screen().and_then(|plugin| plugin.question()).or_else(|| app.plugin_page_view().and_then(|v| v.question()));
    if let Some(question) = question {
        let end = put(buf, r.x + 1, r.y, question, room, Style::new().fg(WARN).add_modifier(Modifier::BOLD));
        put(buf, end, r.y, "  y yes, any other key no", r.right().saturating_sub(end), Style::new().fg(WARN));
    } else if p.no_output {
        put(buf, r.x + 1, r.y, "No audio output: connect speakers or headphones (playback waits for one)", room, Style::new().fg(WARN));
    } else if let Some(msg) = &app.status {
        put(buf, r.x + 1, r.y, msg, room, Style::new());
    } else if loading {
        put(buf, r.x + 1, r.y, "Loading…", room, muted);
    } else if let Some(view) = app.plugin_page_view() {
        // A plugin's settings page, or the marketplace: its own keys.
        put(buf, r.x + 1, r.y, &blocks_ui::hints(view), room, muted);
    } else if app.settings_open() {
        put(buf, r.x + 1, r.y, crate::app::settings::HINT, room, dim);
    } else if let Some(plugin) = app.open_plugin_screen() {
        let transport = if plugin.typing() { Vec::new() } else { source::mode_hints(app.mode_caps(), app.mode_view().is_some(), |c| plugin.uses_key(c)) };
        put(buf, r.x + 1, r.y, &fit_hints(&plugin.hints(), transport, room as usize), room, muted);
    } else {
        put(buf, r.x + 1, r.y, &hint_line_with(app.list_open(), app.page_on_shelf(), room as usize), room, dim);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_thousands_format_on_the_stack() {
        assert_eq!(clock(0.0).as_str(), "0:00");
        assert_eq!(clock(65.9).as_str(), "1:05");
        assert_eq!(clock(3725.0).as_str(), "1:02:05");
        assert_eq!(clock(f64::NAN).as_str(), "0:00");
        assert_eq!(thousands(0).as_str(), "0");
        assert_eq!(thousands(999).as_str(), "999");
        assert_eq!(thousands(50_000).as_str(), "50,000");
        assert_eq!(thousands(1_234_567).as_str(), "1,234,567");
    }

    #[test]
    fn put_truncates_with_an_ellipsis() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        let x = put(&mut buf, 0, 0, "abcdefghijkl", 5, Style::new());
        assert_eq!(x, 5);
        let line: String = (0..10).map(|x| buf[(x, 0)].symbol().to_string()).collect();
        assert_eq!(line, "abcd…     ");
    }
}
