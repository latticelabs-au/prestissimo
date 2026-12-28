//! Drawing. One pass straight into the frame buffer per redraw, touching only the visible rows of
//! any list (a 50,000-song library draws the same 50-odd rows as a 50-song one), with no heap
//! formatting per row.
//!
//! Layout, top to bottom: tabs, title or search box, column headings, the list (with the lyrics
//! pane on its right when shown), a rule, now playing, progress, status.

use crate::app::{blocks_ui, playable, source, App, Cursor, PlayState, View};
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use prestissimo_apple::{ContentRating, LyricLine, Song};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::Frame;
use std::fmt::Write as _;
// The player's look, shared with plugins (and so with the child modules here).
use crate::look::{centered, clock, hline, put, put_named, put_right, scrollbar, width, StackStr, ACCENT, DIM, MUTED, SELECTED_BG, WARN};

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
        top_row(buf, Rect::new(area.x, area.y, area.width, 1), app, false);
        let content = Rect::new(area.x, area.y + 1, area.width, area.height - 1 - FOOTER_ROWS);
        if app.settings_open() {
            settings_ui::title(buf, Rect { height: 1, ..content }, app);
            settings_ui::body(buf, Rect { y: content.y + 1, height: content.height - 1, ..content }, app);
        } else {
            plugin.draw(buf, content, std::time::Instant::now());
        }
        footer(buf, Rect::new(area.x, area.y + area.height - FOOTER_ROWS, area.width, FOOTER_ROWS), app);
        // The keys list and every question, over the content area.
        question_box(buf, content, app);
        return settings_ui::overlay(buf, content, app).flatten();
    }
    let rows = list_rows(area.height) as u16;
    // Song rows and the now-playing bar read the Favourite hearts from this, for this frame.
    let _hearts = actions_ui::Hearts::lend(app);
    top_row(buf, Rect::new(area.x, area.y, area.width, 1), app, true);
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
            // The list takes the pane's border column too: its scroll bar stands there, and the
            // pane's border leaves a cell that is already drawn, so one rule divides them.
            content(buf, Rect { width: body.width - lw + 1, ..body }, app);
            // Only the scroll bar may stand on that column: text that reached it is cleared, so
            // the pane's border has no gap.
            let border = body.x + body.width - lw;
            for y in body.y..body.bottom() {
                let cell = &mut buf[(border, y)];
                if !matches!(cell.symbol(), " " | "│" | "┃") {
                    cell.reset();
                }
            }
            lyrics(buf, Rect { x: body.x + body.width - lw, width: lw, ..body }, app);
        } else {
            lyrics(buf, body, app);
        }
    } else {
        content(buf, body, app);
    }
    // Only the place with the focus shows a bright selection: the list's row is dimmed while the
    // sidebar or the search box has the focus.
    if app.sidebar.focused || (!app.settings_open() && app.search_focused()) {
        dim_selection(buf, body);
    }
    footer(buf, Rect::new(area.x, area.y + area.height - FOOTER_ROWS, area.width, FOOTER_ROWS), app);
    // The sidebar on a terminal too narrow for it beside the list: over the left of the screen.
    if app.sidebar_overlay() {
        let w = crate::sidebar::WIDTH.min(area.width.saturating_sub(4));
        let r = Rect::new(area.x, area.y + 1, w, rows + 2);
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                buf[(x, y)].reset();
            }
        }
        pages_ui::sidebar(buf, r, app);
    }
    // An open actions menu or dialog goes over the content area (and has the text cursor, if
    // any), between the top row and the play bar, which stay whole. So do the keys overlay and
    // every question.
    let content = Rect::new(area.x, area.y + 1, area.width, area.height - 1 - FOOTER_ROWS);
    question_box(buf, content, app);
    if let Some(at) = actions_ui::overlay(buf, content, app) {
        return at;
    }
    if let Some(at) = settings_ui::overlay(buf, content, app) {
        return at;
    }
    cursor
}

/// The open question, if one is, as one box over the content area: its title, the question in
/// bold, its note, and the keys that answer it.
fn question_box<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>) {
    let Some(ask) = app.ask() else { return };
    let w = (area.width.saturating_sub(4)).min(60);
    let text_w = w.saturating_sub(4).max(10) as usize;
    let asked = crate::app::pages::wrap(&ask.question, text_w, 3);
    let note = crate::app::pages::wrap(&ask.note, text_w, 5);
    let note_rows = if note.is_empty() { 0 } else { note.len() + 1 };
    let h = (2 + asked.len() + note_rows + 2) as u16;
    let inner = crate::look::panel(buf, area, w, h, &ask.title);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let mut y = inner.y;
    for line in &asked {
        put(buf, inner.x, y, line, inner.width, Style::new().add_modifier(Modifier::BOLD));
        y += 1;
    }
    if !note.is_empty() {
        y += 1;
        for line in &note {
            if y >= inner.bottom() {
                return;
            }
            put(buf, inner.x, y, line, inner.width, Style::new().fg(MUTED));
            y += 1;
        }
    }
    let keys_y = inner.bottom().saturating_sub(1);
    if keys_y >= y {
        put(buf, inner.x, keys_y, &ask.keys, inner.width, Style::new().fg(WARN));
    }
}

// ---- small helpers ----

/// The background of a selected row in a list that does not have the focus.
const DIMMED_BG: Color = Color::Rgb(26, 26, 34);

/// Dims the selected row (what [`SELECTED_BG`] marks) in `r`: a list without the focus. Only
/// the visible cells are touched.
fn dim_selection(buf: &mut Buffer, r: Rect) {
    let r = r.intersection(buf.area);
    for y in r.y..r.bottom() {
        if buf[(r.x, y)].bg != SELECTED_BG {
            continue;
        }
        for x in r.x..r.right() {
            let cell = &mut buf[(x, y)];
            if cell.bg == SELECTED_BG {
                cell.bg = DIMMED_BG;
            }
        }
    }
}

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

/// What an empty library list says, the same in every view: that there is nothing, and what to
/// do about it.
fn empty_list(buf: &mut Buffer, area: Rect) {
    // The hint breaks only between its three parts, so "Settings › Library › Sync now" is whole
    // on any list wide enough to show it.
    crate::look::empty_list(buf, area, "Nothing here yet", &["Sign in, then", "Settings › Library › Sync now", "brings your library in"]);
}

fn state_symbol(state: PlayState) -> &'static str {
    match state {
        PlayState::Playing => crate::look::PLAYING_MARK,
        PlayState::Paused => crate::look::PAUSED_MARK,
        PlayState::Loading => "…",
        PlayState::Stopped => "■",
    }
}

// ---- header ----

const BRAND: &str = " prestissimo ";

fn brand(buf: &mut Buffer, r: Rect) -> u16 {
    put(buf, r.x, r.y, BRAND, r.width, Style::new().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD)) + 1
}

/// The modes, in order: Apple Music (None), then each plugin with a mode.
fn modes<'a, C: Catalog, E: EngineLink>(app: &'a App<C, E>) -> impl Iterator<Item = (Option<usize>, &'a str)> + 'a {
    std::iter::once((None, "Apple Music")).chain(app.plugin_modes().map(|(i, t)| (Some(i), t)))
}

/// How much of the mode label shows: every mode, every mode but the one on screen, or only the
/// mode `0` moves to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LabelForm {
    Full,
    Short,
    Next,
}

/// The modes a label of this form lists.
fn label_modes<'a, C: Catalog, E: EngineLink>(app: &'a App<C, E>, form: LabelForm) -> impl Iterator<Item = (Option<usize>, &'a str)> + 'a {
    let next = app.mode_after();
    modes(app).filter(move |(m, _)| match form {
        LabelForm::Full => true,
        LabelForm::Short => *m != app.plugin,
        LabelForm::Next => *m == next,
    })
}

/// The width of the mode label of this form (0 without plugins).
fn mode_label_width<C: Catalog, E: EngineLink>(app: &App<C, E>, form: LabelForm) -> u16 {
    if !app.has_modes() {
        return 0;
    }
    let next = app.mode_after();
    let (mut w, mut n) = (0u16, 0u16);
    for (m, title) in label_modes(app, form) {
        w += width(title) as u16 + if m == next { 2 } else { 0 } + if app.mode_heard(m) { 2 } else { 0 };
        n += 1;
    }
    w + 3 * n.saturating_sub(1)
}

/// The mode label at the right end of the top row, the player's own in every mode: Apple Music
/// and each plugin, the one on screen lit, the one `0` moves to with its key, and ▶ after the
/// one heard.
fn mode_label<C: Catalog, E: EngineLink>(buf: &mut Buffer, right: u16, y: u16, app: &App<C, E>, form: LabelForm) {
    let next = app.mode_after();
    let mut x = right.saturating_sub(mode_label_width(app, form) + 1);
    let mut first = true;
    for (m, title) in label_modes(app, form) {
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

/// What the top row shows at one width, the same in every mode. As the width shrinks: the tabs
/// close up, the brand goes, the tabs go short (only the digit of those not selected), the label
/// drops the mode on screen, then keeps only the mode `0` moves to.
struct TopRow {
    brand: bool,
    /// Spaces after each tab.
    trail: u16,
    short: bool,
    label: Option<LabelForm>,
}

/// The widths of Apple Music's tabs: spaced, closed up, and short. Each tab is "N Title" with a
/// space before it (and one after when spaced).
fn tab_widths<C: Catalog, E: EngineLink>(app: &App<C, E>) -> (u16, u16, u16) {
    let labels: u16 = View::ALL.iter().map(|v| 2 + width(v.title()) as u16).sum();
    let n = View::ALL.len() as u16;
    let short: u16 = View::ALL.iter().map(|v| 1 + if *v == app.view { 2 + width(v.title()) as u16 } else { 1 }).sum();
    (labels + 2 * n, labels + n, short)
}

fn top_layout<C: Catalog, E: EngineLink>(app: &App<C, E>, w: u16) -> TopRow {
    let brand = width(BRAND) as u16 + 1;
    let (spaced, closed, short) = tab_widths(app);
    if !app.has_modes() {
        // Without plugins: the brand when the spaced tabs fit with it, the spaced tabs when they fit.
        return TopRow { brand: brand + spaced <= w, trail: u16::from(spaced <= w), short: false, label: None };
    }
    let full = mode_label_width(app, LabelForm::Full) + 2;
    // The brand shows only when the closed-up tabs and the whole label fit with it, whatever mode
    // is on screen, so it comes and goes at the same width everywhere.
    let has_brand = brand + closed + full <= w;
    if brand + spaced + full <= w {
        return TopRow { brand: true, trail: 1, short: false, label: Some(LabelForm::Full) };
    }
    if has_brand {
        return TopRow { brand: true, trail: 0, short: false, label: Some(LabelForm::Full) };
    }
    if closed + full <= w {
        return TopRow { brand: false, trail: 0, short: false, label: Some(LabelForm::Full) };
    }
    let label = [LabelForm::Full, LabelForm::Short, LabelForm::Next].into_iter().find(|&f| short + mode_label_width(app, f) + 2 <= w);
    TopRow { brand: false, trail: 0, short: true, label }
}

/// The top row, one shape in every mode: the brand at the left, Apple Music's tabs after it
/// (only in Apple Music's mode, `tabs`), and the mode label at the right end.
fn top_row<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>, tabs: bool) {
    let t = top_layout(app, r.width);
    let mut x = r.x;
    if t.brand {
        x = brand(buf, r);
    }
    if tabs {
        for (i, v) in View::ALL.iter().enumerate() {
            let selected = *v == app.view;
            let label = if t.short && !selected { "" } else { v.title() };
            x = crate::look::tab(buf, x, r.y, r.right(), i + 1, label, selected, t.trail);
        }
    }
    // In a plugin's mode there are no tabs to make room for, so the way back to the next mode
    // shows even where Apple Music's own row would have none.
    let form = t.label.or_else(|| (!tabs && app.has_modes() && mode_label_width(app, LabelForm::Next) < r.width).then_some(LabelForm::Next));
    if let Some(form) = form {
        mode_label(buf, r.right(), r.y, app, form);
    }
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
    // Every row but Search's is the one shared title row ([`crate::look::title_row`]), as a page's
    // and a plugin's are.
    let row = |buf: &mut Buffer, crumbs: &[&str], count: &str| {
        crate::look::title_row(buf, r.x + 1, r.right().saturating_sub(1), r.y, crumbs, count, "");
    };
    let counted = |n: usize, unit: &str| {
        let mut s = StackStr::new();
        let _ = write!(s, "{} {unit}", thousands(n).as_str());
        s
    };
    match app.view {
        View::Search => return search_ui::title(buf, r, app),
        View::Songs => row(buf, &["Songs"], counted(app.songs.total, "songs").as_str()),
        View::Albums => match &app.albums.open {
            Some(o) => row(buf, &["Albums", &o.item.name], &o.item.artist),
            None => row(buf, &["Albums"], counted(app.albums.items.len(), "albums").as_str()),
        },
        View::Playlists => match &app.playlists.open {
            Some(o) => row(buf, &["Playlists", &o.item.name], counted(o.songs.len(), "songs").as_str()),
            None => row(buf, &["Playlists"], counted(app.playlists.items.len(), "playlists").as_str()),
        },
        View::Queue => row(buf, &["Queue"], counted(app.queue.len(), "songs").as_str()),
        // A page view's page draws its own title (see [`pages_ui`]); this only shows before it
        // exists.
        View::Home | View::New | View::Radio | View::RecentlyAdded | View::MadeForYou | View::Artists => row(buf, &[app.view.title()], ""),
    }
    None
}

// ---- lists ----

/// Where each column of a song row starts and how wide it is.
struct SongCols {
    title: (u16, u16),
    artist: (u16, u16),
    album: (u16, u16),
    time_right: u16,
}

use crate::look::MARK_W;
/// Wide enough for "1:02:05" with a space before it and one after (and a heart before that).
const TIME_W: u16 = 11;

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
            let s = &app.songs;
            if s.total == 0 {
                empty_list(buf, area);
            } else {
                song_headings(buf, head);
                song_rows(buf, rows, s.total, s.cursor, |i| s.row(i), by_id, state);
            }
        }
        View::Albums => match &app.albums.open {
            Some(o) => opened_rows(buf, area, o.songs.len(), o.cursor, |i| o.song(i), by_id, state, Kind::Album(&o.item.artist)),
            None => {
                let c = &app.albums;
                collection_rows(buf, head, rows, ("Album", "Artist", "Year"), c.items.len(), c.cursor, |i| {
                    let a = &c.items[i];
                    (a.name.as_str(), a.artist.as_str(), a.year.map(u32::from), a.track_count, a.rating)
                });
            }
        },
        View::Playlists => match &app.playlists.open {
            Some(o) => opened_rows(buf, area, o.songs.len(), o.cursor, |i| o.song(i), by_id, state, Kind::Songs),
            None => {
                let c = &app.playlists;
                collection_rows(buf, head, rows, ("Playlist", "Curator", ""), c.items.len(), c.cursor, |i| {
                    let p = &c.items[i];
                    let by = p.curator.as_deref().or(p.description.as_deref()).unwrap_or("");
                    (p.name.as_str(), by, None, p.track_count, ContentRating::None)
                });
            }
        },
        View::Queue => {
            let q = &app.queue;
            if q.is_empty() {
                // No column headings over nothing, as in every empty list.
                crate::look::empty_list(buf, area, "The queue is empty", &["Enter plays a list,", "a adds a song"]);
            } else {
                song_headings(buf, head);
                queue_rows(buf, rows, q, app.queue_cursor, state, app.autoplay_on());
            }
        }
        // A page view shows its page (see [`content`]).
        View::Home | View::New | View::Radio | View::RecentlyAdded | View::MadeForYou | View::Artists => {
            centered(buf, rows, "Loading...", Style::new().fg(DIM));
        }
    }
}

/// How a list of songs is laid out: the generic song columns (Title, Artist, Album, Time), or an
/// album's (its track numbers, titles, the artist only where it differs from the album's, time).
#[derive(Clone, Copy)]
enum Kind<'k> {
    Songs,
    /// An album's tracks; its artist.
    Album(&'k str),
}

/// Width of an album's track number column ("12", or "2.05" on a second disc).
const NUM_W: u16 = 5;

/// An album's columns: the track number first (in `title`'s place, which starts after it), the
/// title, the artist where it differs, no album column.
fn album_cols(x: u16, w: u16) -> SongCols {
    let avail = w.saturating_sub(MARK_W + TIME_W + NUM_W);
    let (t, a) = if w >= 60 {
        let t = avail * 3 / 5;
        (t, avail - t)
    } else {
        (avail, 0)
    };
    let tx = x + MARK_W + NUM_W;
    SongCols { title: (tx, t), artist: (tx + t, a), album: (tx + t + a, 0), time_right: x + w - 2 }
}

fn cols_for(kind: Kind<'_>, x: u16, w: u16) -> SongCols {
    match kind {
        Kind::Songs => song_cols(x, w),
        Kind::Album(_) => album_cols(x, w),
    }
}

fn album_headings(buf: &mut Buffer, r: Rect, artists: bool) {
    let style = crate::look::heading_style();
    let c = album_cols(r.x, r.width);
    put_right(buf, c.title.0.saturating_sub(2), r.y, "#", r.x, style);
    put(buf, c.title.0, r.y, "Title", c.title.1, style);
    // Only over a column that has something in it.
    if artists {
        put(buf, c.artist.0, r.y, "Artist", c.artist.1, style);
    }
    put_right(buf, c.time_right, r.y, "Time", r.x, style);
}

/// Whether an album's track is by someone other than the album's artist (the row then names them).
fn other_artist(song: &Song, album_artist: &str) -> bool {
    !(song.artist.is_empty() || song.artist == album_artist || song.album_artist.as_deref() == Some(song.artist.as_str()))
}

/// Whether the Artist heading is worth drawing: always over song columns, over an album's only
/// when one of the visible rows names an artist (the rows shown, no more).
fn artists_shown<'a>(kind: Kind<'_>, cursor: Cursor, height: usize, len: usize, get: &impl Fn(usize) -> Option<&'a Song>) -> bool {
    match kind {
        Kind::Songs => true,
        Kind::Album(by) => (cursor.top..cursor.top.saturating_add(height).min(len)).any(|i| get(i).is_some_and(|s| other_artist(s, by))),
    }
}

fn headings_for(buf: &mut Buffer, r: Rect, kind: Kind<'_>, artists: bool) {
    match kind {
        Kind::Songs => song_headings(buf, r),
        Kind::Album(_) => album_headings(buf, r, artists),
    }
}

fn song_headings(buf: &mut Buffer, r: Rect) {
    let style = crate::look::heading_style();
    let c = song_cols(r.x, r.width);
    put(buf, c.title.0, r.y, "Title", c.title.1, style);
    put(buf, c.artist.0, r.y, "Artist", c.artist.1, style);
    put(buf, c.album.0, r.y, "Album", c.album.1, style);
    put_right(buf, c.time_right, r.y, "Time", r.x, style);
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
    song_rows_as(buf, r, len, cursor, get, current, state, Kind::Songs);
}

#[allow(clippy::too_many_arguments)]
fn song_rows_as<'a>(
    buf: &mut Buffer,
    r: Rect,
    len: usize,
    cursor: Cursor,
    get: impl Fn(usize) -> Option<&'a Song>,
    current: Current<'_>,
    state: PlayState,
    kind: Kind<'_>,
) {
    let c = cols_for(kind, r.x, r.width);
    let end = cursor.top.saturating_add(r.height as usize).min(len);
    for (row, i) in (cursor.top..end).enumerate() {
        let y = r.y + row as u16;
        if i == cursor.selected {
            buf.set_style(Rect::new(r.x, y, r.width, 1), Style::new().bg(SELECTED_BG));
        }
        let song = get(i);
        let mark = song.filter(|s| is_current(s, i, current, state)).map(|_| state);
        match kind {
            Kind::Songs => song_row(buf, &c, r.x, y, song, mark),
            Kind::Album(artist) => album_row(buf, &c, r.x, y, song, mark, artist),
        }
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

/// The styles of a song row, the same in song lists and album pages: the title's, and the
/// other columns': dim when it cannot play, in the accent while it is the current song.
fn row_styles(song: &Song, mark: Option<PlayState>) -> (Style, Style) {
    if !playable(song) {
        (Style::new().fg(DIM), Style::new().fg(DIM))
    } else if mark.is_some() {
        (Style::new().fg(ACCENT).add_modifier(Modifier::BOLD), Style::new().fg(ACCENT))
    } else {
        (Style::new(), Style::new().fg(MUTED))
    }
}

/// The end of every song row: its time at the right, and a heart before it for a Favourite.
fn row_time(buf: &mut Buffer, c: &SongCols, x: u16, y: u16, song: &Song, side: Style) {
    let time_x = put_right(buf, c.time_right, y, clock(song.duration_ms as f64 / 1000.0).as_str(), x, side);
    if actions_ui::loved(song) {
        put(buf, time_x.saturating_sub(2).max(x), y, actions_ui::HEART, 1, Style::new().fg(ACCENT));
    }
}

/// One song row at `y`; `mark` is the play state when it is the current song. A row not loaded
/// yet shows an ellipsis.
fn song_row(buf: &mut Buffer, c: &SongCols, x: u16, y: u16, song: Option<&Song>, mark: Option<PlayState>) {
    let Some(song) = song else {
        put(buf, c.title.0, y, "…", c.title.1, Style::new().fg(DIM));
        return;
    };
    let (main, side) = row_styles(song, mark);
    if let Some(state) = mark {
        put(buf, x + 1, y, state_symbol(state), 1, main);
    }
    put_named(buf, c.title.0, y, &song.name, c.title.1.saturating_sub(1), main, song.rating.is_explicit());
    put(buf, c.artist.0, y, &song.artist, c.artist.1.saturating_sub(1), side);
    put(buf, c.album.0, y, &song.album, c.album.1.saturating_sub(1), side);
    row_time(buf, c, x, y, song, side);
}

/// One track of an album at `y`: its number (disc and track on a later disc), its title, the
/// artist only when it is not the album's, and its time.
fn album_row(buf: &mut Buffer, c: &SongCols, x: u16, y: u16, song: Option<&Song>, mark: Option<PlayState>, album_artist: &str) {
    let Some(song) = song else {
        put(buf, c.title.0, y, "…", c.title.1, Style::new().fg(DIM));
        return;
    };
    let (main, side) = row_styles(song, mark);
    if let Some(state) = mark {
        put(buf, x + 1, y, state_symbol(state), 1, main);
    }
    if let Some(n) = song.track_number.filter(|&n| n > 0) {
        let mut num = StackStr::new();
        match song.disc_number.filter(|&d| d > 1) {
            Some(d) => {
                let _ = write!(num, "{d}.{n:02}");
            }
            None => {
                let _ = write!(num, "{n}");
            }
        }
        put_right(buf, c.title.0.saturating_sub(2), y, num.as_str(), x, side);
    }
    put_named(buf, c.title.0, y, &song.name, c.title.1.saturating_sub(1), main, song.rating.is_explicit());
    // Only a different artist is worth saying.
    if other_artist(song, album_artist) {
        put(buf, c.artist.0, y, &song.artist, c.artist.1.saturating_sub(1), side);
    }
    row_time(buf, c, x, y, song, side);
}

/// A row of a library collection: its name, who it is by, its year, how many songs it has and its
/// rating (an explicit album is marked).
type CollectionRow<'a> = (&'a str, &'a str, Option<u32>, Option<u32>, ContentRating);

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
        // The headings' row is part of the empty list's room, as in the Songs view.
        empty_list(buf, Rect { y: head.y, height: r.height + head.height, ..r });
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
        let (name, by, year, count, rating) = get(i);
        put_named(buf, nx, y, name, name_w.saturating_sub(1), Style::new(), rating.is_explicit());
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
    kind: Kind<'_>,
) {
    if area.height == 0 {
        return;
    }
    let c = cols_for(kind, area.x, area.width);
    put(buf, c.title.0, area.y, ACTIONS, area.right().saturating_sub(c.title.0 + 1), Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
    let below = area.height - 1;
    let head = Rect { y: area.y + 1, height: below.min(1), ..area };
    if head.height == 0 {
        return;
    }
    let rows = Rect { y: area.y + 2, height: below - 1, ..area };
    let cursor = showing(cursor, rows.height as usize);
    headings_for(buf, head, kind, artists_shown(kind, cursor, rows.height as usize, len, &get));
    song_rows_as(buf, rows, len, cursor, get, current, state, kind);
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

/// What the status line's hints depend on in Apple Music's mode (see [`music_hints`]).
#[derive(Clone, Copy)]
struct HintCtx<'a> {
    /// An album or playlist is open: `P` and `S` play all of it.
    list_open: bool,
    /// A page's shelf is selected: the arrows move along it.
    on_shelf: bool,
    /// What the heard source can do.
    caps: source::Caps,
    /// The Space hint for the heard source's state.
    space: &'static str,
    /// A page or the browse categories failed to load: `r` asks again.
    retry: bool,
    /// The sidebar is on screen, and has the focus.
    sidebar_shown: bool,
    sidebar_focused: bool,
    /// The search box has the focus: typing.
    typing: bool,
    /// The title of the mode `0` moves to; None without plugins.
    next_mode: Option<&'a str>,
}

impl Default for HintCtx<'_> {
    fn default() -> Self {
        HintCtx { list_open: false, on_shelf: false, caps: source::Caps::default(), space: source::SPACE_HINT, retry: false, sidebar_shown: false, sidebar_focused: false, typing: false, next_mode: None }
    }
}

/// Apple Music's own key hints, each with its rank and its place among the shared hints
/// ([`source::shared_hints`]: space, next, seek, volume, mute, quit, settings and keys are
/// those, typed once in `source.rs`): when the line does not fit, the highest rank goes first
/// (the later of equal ranks first). `P` and `S` only while an album or playlist is open.
/// `. actions` is the one hint that says how to reach the actions menu (Copy Link, Go to Artist,
/// Add to Playlist and the rest), so it outlasts `a add`, `P play all` and `S shuffle all` at
/// every width. Its rank is `P`'s and `S`'s, and its place is before theirs (right after `enter
/// play`, the other key of the row under the cursor), so of the three the later two go first.
/// Rank 1 would drop `, settings` before it, since the later of equal ranks goes first.
const OWN_HINTS: [(&str, u8, u16, bool); 11] = [
    ("/ search", 1, 0, false),
    ("enter play", 0, 10, false),
    (". actions", 2, 15, false),
    ("P play all", 2, 20, true),
    ("S shuffle all", 2, 30, true),
    ("a add", 4, source::at::VOLUME + 10, false),
    ("A next", 6, source::at::VOLUME + 20, false),
    ("s shuffle queue", 4, source::at::VOLUME + 30, false),
    ("o autoplay", 8, source::at::VOLUME + 50, false),
    ("l lyrics", 7, source::at::VOLUME + 60, false),
    ("1-9 views", 9, source::at::MUTE + 10, false),
];

/// Apple Music's hints for its status line, own and shared, in one list: first match wins. The
/// search box (typing: no transport hints, Space, n, p and q type text), the sidebar with the
/// focus, then the list or page, with `r retry` where a load failed and the sidebar words that
/// say what `tab` and `b` do now.
fn music_hints(c: &HintCtx<'_>) -> Vec<source::Hint> {
    use source::Hint;
    if c.typing {
        let mut hints = vec![Hint::new("type to search", 0, 0), Hint::new("enter play", 0, 10), Hint::new("tab results", 2, 20), Hint::new("esc leave", 2, 30)];
        hints.extend(source::typing_hints(c.next_mode));
        return hints;
    }
    let mut hints: Vec<Hint> = Vec::with_capacity(24);
    if c.sidebar_focused {
        hints.extend([Hint::new("↑/↓ choose", 0, 0), Hint::new("enter open", 0, 10), Hint::new("tab focus list", 2, 20), Hint::new("b hide sidebar", 4, 30)]);
    } else {
        hints.extend(OWN_HINTS.iter().filter(|h| c.list_open || !h.3).map(|h| Hint::new(h.0, h.1, h.2)));
        hints.push(Hint::new(if c.retry { "r retry" } else { "r repeat" }, 7, source::at::VOLUME + 40));
        hints.push(Hint::new("tab focus sidebar", 9, source::at::MUTE + 20));
        hints.push(Hint::new(if c.sidebar_shown { "b hide sidebar" } else { "b show sidebar" }, 9, source::at::MUTE + 30));
    }
    hints.extend(source::shared_hints(c.caps, c.on_shelf, c.space, |_| false));
    hints
}

/// The help bar's text for a line `max` cells wide with the list closed or open, as the status
/// line has it by default: the hints that fit, lowest-value ones dropped first, two spaces apart.
pub fn hint_line(list_open: bool, max: usize) -> String {
    hint_line_with(list_open, false, max)
}

/// [`hint_line`], and `on_shelf` when a page's shelf is selected (the arrows move along it).
pub fn hint_line_with(list_open: bool, on_shelf: bool, max: usize) -> String {
    source::fit_hints(music_hints(&HintCtx { list_open, on_shelf, ..HintCtx::default() }), max)
}

/// The keys of an open overlay (a question, the actions menu, the keys list), as hints: only
/// these show while it is open. None when no overlay is open.
fn overlay_hints<C: Catalog, E: EngineLink>(app: &App<C, E>) -> Option<Vec<source::Hint>> {
    use crate::actions::Mode;
    fn words(text: &str) -> Vec<source::Hint> {
        text.split("  ").enumerate().map(|(i, h)| source::Hint::new(h.to_owned(), 0, i as u16)).collect()
    }
    if let Some(ask) = app.ask() {
        return Some(words(&ask.keys));
    }
    if app.settings().keys.is_some() {
        return Some(words("↑/↓ scroll  esc close"));
    }
    match app.actions_mode() {
        Mode::Closed | Mode::Confirm(_) => None,
        Mode::Menu(m) => {
            let verb = m.choices.get(m.selected).map_or_else(|| "choose".to_owned(), |c| c.label().to_lowercase());
            Some(words(&format!("↑/↓ choose  enter {verb}  esc close")))
        }
        Mode::Picker(_) => Some(words("↑/↓ choose  enter add  esc cancel")),
        Mode::Naming(_) => Some(words("enter create  esc cancel")),
        Mode::Credits(c) => Some(words(if matches!(&c.state, crate::actions::CreditsState::Lines(l) if l.len() > app.rows()) { "↑/↓ scroll  esc close" } else { "esc close" })),
    }
}

/// The title of the mode `0` moves to; None without plugins.
fn next_mode_title<C: Catalog, E: EngineLink>(app: &App<C, E>) -> Option<&str> {
    if !app.has_modes() {
        return None;
    }
    match app.mode_after() {
        None => Some("Apple Music"),
        Some(i) => app.plugin_modes().find(|(m, _)| *m == i).map(|(_, t)| t),
    }
}

// ---- lyrics ----

fn lyrics<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>) {
    for y in area.y..area.bottom() {
        let cell = &mut buf[(area.x, y)];
        // The list's scroll bar may stand on the border column already.
        if cell.symbol() == " " {
            cell.set_symbol("│").set_style(Style::new().fg(DIM));
        }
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
    let (rows, w) = (body.height as usize, body.width as usize);
    let first = match current {
        // Unsynced lyrics the user scrolled: where they left them (until the next song).
        None if !synced && app.lyrics_scrolled().is_some() => app.lyrics_scrolled().unwrap_or(0).min(l.lines.len() - 1),
        // The current line a third of the way down: step back over the lines above it while the
        // rows they take (wrapped) fit in that third.
        Some(c) => {
            let (mut first, mut used) = (c, 0);
            while first > 0 {
                let above = wrapped_rows(&l.lines[first - 1].text, w, rows + 1);
                if used + above > rows / 3 {
                    break;
                }
                used += above;
                first -= 1;
            }
            first
        }
        // Unsynced lyrics follow the song: the further in, the further down the text.
        None if !synced && app.player.duration > 0.0 => {
            let frac = (app.player.shown / app.player.duration).clamp(0.0, 1.0);
            // The last start is the one that fills the pane to the end of the text: walk back
            // from the last line while the rows (wrapped) fit. At most `rows` lines.
            let (mut last_start, mut used) = (l.lines.len(), 0);
            while last_start > 0 {
                let above = wrapped_rows(&l.lines[last_start - 1].text, w, rows + 1);
                if used + above > rows {
                    break;
                }
                used += above;
                last_start -= 1;
            }
            // A line taller than the pane still shows: never start past the last line.
            (frac * last_start.min(l.lines.len() - 1) as f64).round() as usize
        }
        None => 0,
    };
    app.note_lyrics_drawn(first, rows, w);
    let mut row = 0;
    for (i, line) in l.lines.iter().enumerate().skip(first) {
        let style = if Some(i) == current {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else if synced {
            Style::new().fg(MUTED)
        } else {
            Style::new()
        };
        for part in wrap(&line.text, w) {
            if row >= rows {
                return;
            }
            put(buf, body.x, body.y + row as u16, part, body.width, style);
            row += 1;
        }
    }
}

/// `text` cut into lines of at most `w` cells, at spaces where it can be (a word longer than the
/// line is cut where it must be); an empty text is one empty line. Nothing is allocated.
fn wrap(text: &str, w: usize) -> impl Iterator<Item = &str> {
    let mut rest = Some(text.trim_end());
    std::iter::from_fn(move || {
        let s = rest?;
        if w == 0 {
            rest = None;
            return Some(s);
        }
        // The longest prefix that fits, and the last space in it. The scan stops at the first
        // cell past the line, so a row costs its own width, not the rest of the text.
        let (mut end, mut cells, mut space, mut all) = (0, 0, None, true);
        for (i, c) in s.char_indices() {
            let cw = width(c.encode_utf8(&mut [0; 4]));
            if cells + cw > w {
                all = false;
                break;
            }
            cells += cw;
            end = i + c.len_utf8();
            if c == ' ' {
                space = Some(i);
            }
        }
        if all {
            rest = None;
            return Some(s);
        }
        // Break at the space unless that leaves nothing (a long word at the start).
        let (line, next) = match space.filter(|&i| i > 0) {
            Some(i) if !s[end..].starts_with(' ') => (&s[..i], &s[i + 1..]),
            _ => (&s[..end.max(s.chars().next().map_or(0, char::len_utf8))], &s[end.max(s.chars().next().map_or(0, char::len_utf8))..]),
        };
        rest = Some(next.trim_start());
        Some(line.trim_end())
    })
}

/// The first line of the lyrics a page down starts at, when the pane shows `rows` rows `w` cells
/// wide from line `first`: the first line that did not show whole, so no line goes unseen (at
/// least the next one when one line fills the pane).
pub(crate) fn lyrics_page_down(lines: &[LyricLine], first: usize, rows: usize, w: usize) -> usize {
    let mut used = 0;
    for (i, line) in lines.iter().enumerate().skip(first) {
        used += wrapped_rows(&line.text, w, rows + 1);
        if used > rows {
            return i.max(first + 1);
        }
    }
    lines.len().saturating_sub(1)
}

/// The first line of the lyrics a page up starts at: the lines above `first` that fill the pane,
/// at least the one before it.
pub(crate) fn lyrics_page_up(lines: &[LyricLine], first: usize, rows: usize, w: usize) -> usize {
    let (mut at, mut used) = (first.min(lines.len()), 0);
    while at > 0 {
        let r = wrapped_rows(&lines[at - 1].text, w, rows + 1);
        if used + r > rows && at < first {
            break;
        }
        used += r;
        at -= 1;
        if used > rows {
            break;
        }
    }
    at
}

/// How many rows `text` takes at `w` cells, counted up to `cap` (a line past the pane is not
/// measured further).
fn wrapped_rows(text: &str, w: usize, cap: usize) -> usize {
    wrap(text, w).take(cap).count()
}

// ---- footer ----

/// The footer, the same in every mode: a rule, the play bar for the mode's source, and the status
/// line.
fn footer<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>) {
    hline(buf, r.x, r.y, r.width, "─", Style::new().fg(DIM));
    let view = app.heard_view();
    playbar::draw(buf, Rect::new(r.x, r.y + 1, r.width, 2), view.as_ref(), &app.heard_marks(), app.volume);
    status_line(buf, Rect::new(r.x, r.y + 3, r.width, 1), app, view.as_ref());
}

/// The status line, the same in every mode. In order: a passing message (until the next key), the
/// keys of an open overlay or question (they come first: an overlay is open only while the user
/// answers it), the lasting problem (a fatal engine error, or no audio output: they stay until
/// resolved, and come back after a message), Loading, then the key
/// hints of the mode on screen. A question is a box, not a line (see [`question_box`]).
fn status_line<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>, view: Option<&source::PlayView<'_>>) {
    let loading = view.is_some_and(|v| v.state == PlayState::Loading);
    let space = source::space_hint(view);
    let muted = Style::new().fg(MUTED);
    let dim = Style::new().fg(DIM);
    let p = &app.player;
    let room = r.width.saturating_sub(1);
    let at = r.x + 1;
    let fit = |hints: Vec<source::Hint>| source::fit_hints(hints, room as usize);
    if let Some(msg) = &app.status {
        put(buf, at, r.y, msg, room, Style::new());
    } else if let Some(hints) = overlay_hints(app) {
        // An open overlay's keys come first: it is the user's answer to the problem, not hidden by it.
        put(buf, at, r.y, &fit(hints), room, dim);
    } else if let Some(problem) = app.problem() {
        // Bold in the warning colour; the missing output is added when it fits.
        let warn = Style::new().fg(WARN).add_modifier(Modifier::BOLD);
        let end = put(buf, at, r.y, problem, room, warn);
        if p.no_output {
            let also = " · no audio output";
            if width(problem) + width(also) <= room as usize {
                put(buf, end, r.y, also, r.right().saturating_sub(end), Style::new().fg(WARN));
            }
        }
    } else if p.no_output {
        put(buf, at, r.y, "No audio output: connect speakers or headphones (playback waits for one)", room, Style::new().fg(WARN).add_modifier(Modifier::BOLD));
    } else if loading {
        put(buf, at, r.y, "Loading…", room, muted);
    } else if let Some(view) = app.plugin_page_view() {
        // A plugin's settings page, or the marketplace: its own keys.
        put(buf, at, r.y, &fit(blocks_ui::hint_list(view)), room, dim);
    } else if app.settings_open() {
        put(buf, at, r.y, crate::app::settings::HINT, room, dim);
    } else if let Some(plugin) = app.open_plugin_screen() {
        let shared = if plugin.typing() { source::typing_hints(next_mode_title(app)) } else { source::shared_hints(app.heard_caps(), plugin.arrows_move(), space, |c| plugin.uses_key(c)) };
        put(buf, at, r.y, &fit(plugin.hints().into_iter().chain(shared).collect()), room, dim);
    } else {
        let ctx = HintCtx {
            list_open: app.list_open(),
            on_shelf: app.page_on_shelf(),
            caps: app.heard_caps(),
            space,
            retry: app.retry_offered(),
            sidebar_shown: app.sidebar.shown_at(r.width),
            sidebar_focused: app.sidebar.focused,
            typing: app.search_focused(),
            next_mode: next_mode_title(app),
        };
        put(buf, at, r.y, &fit(music_hints(&ctx)), room, dim);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One list of the transport and harness hints, one fitting function: Apple Music's help bar
    /// and a plugin's keep and drop the shared hints by the same ranks, at any width.
    #[test]
    fn both_modes_fit_the_shared_hints_the_same_way() {
        let shared = source::shared_hints(source::Caps::default(), false, source::SPACE_HINT, |_| false);
        for max in [200, 80, 60, 40] {
            let music = hint_line(false, max);
            let own = source::Hint::new("j/k move  enter open", 0, 0);
            let plugin = source::fit_hints(std::iter::once(own).chain(shared.iter().cloned()).collect(), max);
            for (mode, line) in [("music", &music), ("plugin", &plugin)] {
                assert!(width(line) <= max.max(width(line.split("  ").next().unwrap_or(""))), "{mode} at {max}: {line}");
                let rank_of = |kept: bool| shared.iter().filter(move |h| line.contains(&*h.text) == kept).map(|h| h.rank);
                if let (Some(kept), Some(dropped)) = (rank_of(true).max(), rank_of(false).min()) {
                    assert!(kept <= dropped, "{mode} at {max} kept a rank {kept} hint and dropped a rank {dropped} one: {line}");
                }
            }
            if max == 200 {
                let order = |line: &str| shared.iter().map(|h| line.find(&*h.text).unwrap_or(usize::MAX)).collect::<Vec<_>>();
                for line in [&music, &plugin] {
                    assert!(shared.iter().all(|h| line.contains(&*h.text)), "{line}");
                    let at = order(line);
                    assert!(at.windows(2).all(|w| w[0] < w[1]), "the shared hints come in one order: {line}");
                }
            }
        }
        assert!(hint_line(false, 80).contains(source::SPACE_HINT));
    }

    /// A plugin's own hints carry ranks as Apple Music's do, so a long set (Audiobooks' Library
    /// tab) drops its own low-rank ones with the shared ones in the one order, and the shared
    /// hints that Apple Music keeps at that width are kept in the plugin's mode too.
    #[test]
    fn a_long_set_of_plugin_hints_leaves_the_same_shared_hints_as_apple_music() {
        let own = |texts: &[(&str, u8)]| -> Vec<source::Hint> { texts.iter().enumerate().map(|(i, (t, r))| source::Hint::new(t.to_string(), *r, 10 + i as u16)).collect() };
        let library = own(&[("P play", 2), ("s sort: title", 2), ("r refresh", 2), ("X sign out", 2), ("/ search", 1), ("0 Apple Music", 4)]);
        let shared = source::shared_hints(source::Caps::default(), false, source::SPACE_HINT, |_| false);
        for max in [79, 60] {
            let music = hint_line(false, max);
            let plugin = source::fit_hints(library.iter().cloned().chain(shared.iter().cloned()).collect(), max);
            assert!(width(&plugin) <= max, "{plugin}");
            for h in shared.iter().filter(|h| h.rank <= 1) {
                assert!(music.contains(&*h.text) && plugin.contains(&*h.text), "{} at {max}\nmusic: {music}\nplugin: {plugin}", h.text);
            }
            // Dropped by rank: the way to the next mode before the plugin's actions' keys.
            assert!(!plugin.contains("0 Apple Music") || plugin.contains("X sign out"), "{plugin}");
        }
    }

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
