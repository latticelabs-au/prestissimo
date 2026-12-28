//! The search view's drawing (SEARCH track): the search box with what it found, and the list's
//! sections (see crate::app::search), each under its header: Top Results, the library's songs,
//! albums, artists and playlists, then Apple Music's; or, with the box empty, the browse
//! categories. Only the visible rows are touched.

use super::{
    centered, hline, opened_rows, put, put_named, put_right, scrollbar, song_cols, song_row, thousands, width, Current, Kind, SongCols,
    ACCENT, DIM, MUTED, SELECTED_BG, WARN,
};
use crate::app::search::{CatalogState, LandingState, SearchRow, SearchState, Section};
use crate::app::{App, PlayState};
use crate::catalog::Catalog;
use crate::engine::EngineLink;
use prestissimo_apple::browse::{CategoryKind, Item};
use prestissimo_apple::Album;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};

/// "1 album", "12 albums", "500+ songs".
fn count(n: usize, one: &str, many: &str, capped: bool) -> String {
    match n {
        1 => format!("1 {one}"),
        n if capped => format!("{}+ {many}", thousands(n).as_str()),
        n => format!("{} {many}", thousands(n).as_str()),
    }
}

/// The search box line: the query (or a hint), and on the right what it found.
pub(super) fn title<C: Catalog, E: EngineLink>(buf: &mut Buffer, r: Rect, app: &App<C, E>) -> Option<Position> {
    let heading = Style::new().add_modifier(Modifier::BOLD);
    let muted = Style::new().fg(MUTED);
    let s = &app.search;
    if let Some(a) = &s.album {
        // An album opened from the results: where it came from, as the Albums view says.
        let mut x = put(buf, r.x + 1, r.y, "Search › ", r.width, muted);
        x = put_named(buf, x, r.y, &a.open.item.name, r.right().saturating_sub(x), heading, a.open.item.rating.is_explicit());
        x = put(buf, x, r.y, " · ", r.right().saturating_sub(x), muted);
        x = put(buf, x, r.y, &a.open.item.artist, r.right().saturating_sub(x), muted);
        if a.from_catalog {
            put(buf, x, r.y, " · Apple Music", r.right().saturating_sub(x), muted);
        }
        return None;
    }
    let focused = app.search_focused();
    let prompt = if focused { Style::new().fg(ACCENT).add_modifier(Modifier::BOLD) } else { muted };
    let x = put(buf, r.x, r.y, " / ", r.width, prompt);
    let found = if s.browsing() { String::new() } else { found_line(s) };
    // The query has its room first: what was found is cut, never the query.
    let query_end = if s.query.is_empty() { x } else { (x + width(&s.query) as u16 + 1).min(r.right()) };
    let count_x = put_right(buf, r.right(), r.y, &found, query_end.max(x), muted);
    let room = count_x.saturating_sub(x + 1);
    if s.query.is_empty() {
        let hint = match (focused, app.catalog_search_on()) {
            (true, true) => "type to search your library and Apple Music",
            (true, false) => "type to search your library",
            (false, true) => "press / to search your library and Apple Music",
            (false, false) => "press / to search your library",
        };
        put(buf, x, r.y, hint, room, Style::new().fg(DIM));
    } else {
        put(buf, x, r.y, &s.query, room, Style::new());
    }
    focused.then(|| Position::new((x + width(&s.query[..s.caret]) as u16).min(r.right() - 1), r.y))
}

/// What a query found, for the right of the search box: "3 songs · 2 albums · 1 artist ·
/// 12 on Apple Music ", or "no matches ".
fn found_line(s: &SearchState) -> String {
    let mut parts: Vec<String> = Vec::new();
    let n = s.results.len();
    if n > 0 {
        parts.push(count(n, "song", "songs", n >= crate::app::SEARCH_LIMIT));
    }
    for (k, one, many) in [(s.albums.len(), "album", "albums"), (s.artists.len(), "artist", "artists"), (s.playlists.len(), "playlist", "playlists")] {
        if k > 0 {
            parts.push(count(k, one, many, false));
        }
    }
    if parts.is_empty() {
        parts.push(if s.catalog_shown() { "none in your library" } else { "no matches" }.to_string());
    }
    // Where the Apple Music search stands shows up here too, at the top, not only under the
    // library's rows.
    match &s.catalog.state {
        CatalogState::Pending => parts.push("searching Apple Music...".into()),
        // The reason is on the Apple Music header below.
        CatalogState::Failed(_) => parts.push("Apple Music failed".into()),
        CatalogState::Ready | CatalogState::Off => {
            let more = s.catalog.listed();
            if s.catalog_shown() && more > 0 {
                parts.push(format!("{more} on Apple Music"));
            }
        }
    }
    let mut line = parts.join(" · ");
    line.push(' ');
    line
}

/// The list: an album opened in place of the rows, or the rows (under the song column headings).
pub(super) fn list<C: Catalog, E: EngineLink>(buf: &mut Buffer, area: Rect, app: &App<C, E>, current: Current<'_>, state: PlayState) {
    let rows = Rect { y: area.y + 1, height: area.height.saturating_sub(1), ..area };
    let s = &app.search;
    if let Some(a) = &s.album {
        // An album opened from the results: its tracks like any opened album, or a word on where
        // they are.
        let o = &a.open;
        if !o.songs.is_empty() {
            opened_rows(buf, area, o.songs.len(), o.cursor, |i| o.song(i), current, state, Kind::Album(&o.item.artist));
            return;
        }
        // No headings over an empty view, loading or failed.
        let msg = match (&a.loading, a.from_catalog) {
            (Some(_), _) => "Loading...",
            (None, true) => "This album could not be loaded from Apple Music",
            (None, false) => "No songs of this album are in your library",
        };
        centered(buf, rows, msg, Style::new().fg(DIM));
        return;
    }
    // No column headings: a row holds songs, albums, artists and more under one another, so each
    // row says what it is (see [`columns`]).
    if s.row_count() == 0 {
        let msg = match (s.browsing(), app.catalog_search_on()) {
            (true, true) => "Search your library and Apple Music: press / and type",
            (true, false) => "Search your library: press / and type",
            (false, _) => "No songs match",
        };
        centered(buf, rows, msg, Style::new().fg(DIM));
    } else {
        // The rows take the heading row's place too.
        search_rows(buf, area, s, current, state);
    }
}

/// The rows, one list under one cursor. Only the visible rows are touched.
fn search_rows(buf: &mut Buffer, r: Rect, s: &SearchState, current: Current<'_>, state: PlayState) {
    let c = song_cols(r.x, r.width);
    let len = s.row_count();
    let cursor = s.cursor;
    let end = cursor.top.saturating_add(r.height as usize).min(len);
    for (row, i) in (cursor.top..end).enumerate() {
        let y = r.y + row as u16;
        let line = Rect::new(r.x, y, r.width, 1);
        let Some(item) = s.row(i) else { continue };
        if let SearchRow::Header(section) = item {
            header(buf, line, &c, s, section);
            continue;
        }
        if let SearchRow::More(section, n) = item {
            if i == cursor.selected {
                buf.set_style(line, Style::new().bg(SELECTED_BG));
            }
            more_row(buf, &c, y, section, n);
            continue;
        }
        if i == cursor.selected {
            buf.set_style(line, Style::new().bg(SELECTED_BG));
        }
        match item {
            SearchRow::Library(song) | SearchRow::Catalog(song) | SearchRow::Top(Item::Song(song)) => {
                let mark = super::is_current(song, i, current, state).then_some(state);
                song_row(buf, &c, r.x, y, Some(song), mark);
            }
            SearchRow::Album(a) | SearchRow::CatalogAlbum(a) | SearchRow::Top(Item::Album(a)) => album_row(buf, &c, r.x, y, a),
            other => {
                if let Some(it) = other.item() {
                    item_row(buf, &c, r.x, y, &it);
                }
            }
        }
    }
    scrollbar(buf, r, len, cursor.top);
}

/// The "Show all" row ending a section cut short.
fn more_row(buf: &mut Buffer, c: &SongCols, y: u16, section: Section, n: usize) {
    let noun = match section {
        Section::Songs | Section::CatalogSongs => ("song", "songs"),
        Section::Albums | Section::CatalogAlbums => ("album", "albums"),
        Section::Artists | Section::CatalogArtists => ("artist", "artists"),
        Section::Playlists | Section::CatalogPlaylists => ("playlist", "playlists"),
        Section::CatalogStations => ("station", "stations"),
        Section::CatalogShows => ("radio show", "radio shows"),
        Section::Browse(_) | Section::BrowseStatus | Section::Top | Section::AppleMusic => ("row", "rows"),
    };
    let text = format!("Show {n} more {} (Enter)", if n == 1 { noun.0 } else { noun.1 });
    put(buf, c.title.0, y, &text, c.time_right.saturating_sub(c.title.0), Style::new().fg(ACCENT));
}

/// One album row, in the song columns: its name, its artist, "Album" and its year, and how many
/// songs it has at the right (wider than a time: the other columns stop short of it).
fn album_row(buf: &mut Buffer, c: &SongCols, x: u16, y: u16, album: &Album) {
    let year = album.year.map_or_else(|| "Album".to_string(), |y| format!("Album · {y}"));
    let songs = album.track_count.filter(|&n| n > 0).map(|n| count(n as usize, "song", "songs", false));
    columns(buf, c, x, y, (&album.name, &album.artist, &year, songs.as_deref()), album.rating.is_explicit());
}

/// Any other row (an artist, playlist, station, radio show or category): its name, a line about
/// it, what it is, and a count at the right when it has one.
fn item_row(buf: &mut Buffer, c: &SongCols, x: u16, y: u16, item: &Item) {
    let (name, detail, kind, n): (&str, &str, &str, Option<u32>) = match item {
        Item::Artist(a) => (&a.name, "", "Artist", None),
        Item::Playlist(p) => (&p.name, p.curator.as_deref().or(p.description.as_deref()).unwrap_or(""), "Playlist", p.track_count),
        Item::Station(st) => (&st.name, &st.subtitle, if st.live { "Live radio" } else { "Station" }, None),
        Item::Show(sh) => (&sh.name, &sh.subtitle, if sh.episode { "Episode" } else { "Radio show" }, None),
        Item::Category(cat) => (&cat.name, "", if cat.kind == CategoryKind::Genre { "Genre" } else { "Category" }, None),
        Item::Song(s) => (&s.name, &s.artist, "Song", None),
        Item::Album(a) => (&a.name, &a.artist, "Album", a.track_count),
    };
    let explicit = match item {
        Item::Song(s) => s.rating.is_explicit(),
        Item::Album(a) => a.rating.is_explicit(),
        _ => false,
    };
    let songs = n.filter(|&n| n > 0).map(|n| count(n as usize, "song", "songs", false));
    columns(buf, c, x, y, (name, detail, kind, songs.as_deref()), explicit);
}

/// A row of four texts in the song columns; the fourth right-aligned under Time (the others stop
/// short of it).
fn columns(buf: &mut Buffer, c: &SongCols, x: u16, y: u16, (main, side, third, right): (&str, &str, &str, Option<&str>), explicit: bool) {
    let muted = Style::new().fg(MUTED);
    let mut end = c.time_right;
    if let Some(text) = right {
        end = put_right(buf, c.time_right, y, text, x, muted).saturating_sub(1);
    }
    // A column's width, cut where the count starts.
    let room = |col: (u16, u16)| col.1.saturating_sub(1).min(end.saturating_sub(col.0));
    if c.artist.1 == 0 {
        // Only the title column is left: the kind follows the name ("An Album · Album"), and the
        // name is cut first so the kind stays whole.
        let tail = format!(" · {third}");
        let tail_w = width(&tail) as u16;
        let room_t = room(c.title);
        if room_t > tail_w + 3 {
            let x_end = put_named(buf, c.title.0, y, main, room_t - tail_w, Style::new(), explicit);
            put(buf, x_end, y, &tail, room_t.saturating_sub(x_end - c.title.0), muted);
        } else {
            put_named(buf, c.title.0, y, main, room_t, Style::new(), explicit);
        }
        return;
    }
    put_named(buf, c.title.0, y, main, room(c.title), Style::new(), explicit);
    if c.album.1 == 0 {
        // No album column at this width: the kind goes ahead of the detail in the second one,
        // as Apple Music says it ("Album · An Artist").
        let both = if side.is_empty() { third.to_string() } else { format!("{third} · {side}") };
        put(buf, c.artist.0, y, &both, room(c.artist), muted);
        return;
    }
    put(buf, c.artist.0, y, side, room(c.artist), muted);
    put(buf, c.album.0, y, third, room(c.album), muted);
}

/// A section's header: its title, a note, then a rule to the right edge.
fn header(buf: &mut Buffer, r: Rect, c: &SongCols, s: &SearchState, section: Section) {
    let muted = Style::new().fg(MUTED);
    let lib = |n: usize, one: &str, many: &str, capped: bool| format!("{} in your library", count(n, one, many, capped));
    let am = |n: usize, one: &str, many: &str| count(n, one, many, false);
    let cat = &s.catalog;
    let (title, note, style): (String, String, Style) = match section {
        Section::Browse(i) => {
            let Some(shelf) = s.landing.shelves.get(i) else { return };
            let genres = shelf.items.iter().all(|it| matches!(it, Item::Category(c) if c.kind == CategoryKind::Genre));
            let n = shelf.items.len();
            (shelf.title.clone(), if genres { am(n, "genre", "genres") } else { am(n, "category", "categories") }, muted)
        }
        Section::BrowseStatus => match &s.landing.state {
            LandingState::Failed(why) => ("Browse Categories".into(), format!("{why} · r to retry"), Style::new().fg(WARN)),
            _ => ("Browse Categories".into(), "Loading...".into(), muted),
        },
        Section::Top => ("Top Results".into(), "on Apple Music".into(), muted),
        Section::Songs => ("Songs".into(), lib(s.results.len(), "song", "songs", s.results.len() >= crate::app::SEARCH_LIMIT), muted),
        Section::Albums => ("Albums".into(), lib(s.albums.len(), "album", "albums", false), muted),
        Section::Artists => ("Artists".into(), lib(s.artists.len(), "artist", "artists", false), muted),
        Section::Playlists => ("Playlists".into(), lib(s.playlists.len(), "playlist", "playlists", false), muted),
        Section::AppleMusic => {
            let (note, style) = apple_music_note(s);
            ("Apple Music".into(), note, style)
        }
        Section::CatalogArtists => ("Artists on Apple Music".into(), am(cat.artists.len(), "artist", "artists"), muted),
        Section::CatalogAlbums => ("Albums on Apple Music".into(), am(cat.albums.len(), "album", "albums"), muted),
        Section::CatalogSongs => ("Songs on Apple Music".into(), am(cat.songs.len(), "song", "songs"), muted),
        Section::CatalogPlaylists => ("Playlists on Apple Music".into(), am(cat.playlists.len(), "playlist", "playlists"), muted),
        Section::CatalogStations => ("Stations on Apple Music".into(), am(cat.stations.len(), "station", "stations"), muted),
        Section::CatalogShows => ("Radio Shows on Apple Music".into(), am(cat.shows.len(), "radio show", "radio shows"), muted),
    };
    let right = r.right().saturating_sub(1);
    let title_style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let mut x = put(buf, c.title.0, r.y, &title, right.saturating_sub(c.title.0), title_style);
    if !note.is_empty() {
        x = put(buf, x + 2, r.y, &note, right.saturating_sub(x + 2), style);
    }
    if right > x + 2 {
        hline(buf, x + 1, r.y, right - x - 1, "─", Style::new().fg(DIM));
    }
}

/// How the Apple Music search stands: searching, the short reason it failed, or what it found
/// beyond the library ("2 more songs · 1 album").
fn apple_music_note(s: &SearchState) -> (String, Style) {
    let muted = Style::new().fg(MUTED);
    let c = &s.catalog;
    match &c.state {
        CatalogState::Off => (String::new(), muted),
        CatalogState::Pending => ("Searching Apple Music...".into(), muted),
        CatalogState::Failed(why) => (why.clone(), Style::new().fg(WARN)),
        CatalogState::Ready => {
            let mut parts: Vec<String> = Vec::new();
            match c.songs.len() {
                0 => {}
                1 => parts.push("1 more song".into()),
                n => parts.push(format!("{n} more songs")),
            }
            for (n, one, many) in [
                (c.albums.len(), "album", "albums"),
                (c.artists.len(), "artist", "artists"),
                (c.playlists.len(), "playlist", "playlists"),
                (c.stations.len(), "station", "stations"),
                (c.shows.len(), "radio show", "radio shows"),
            ] {
                if n > 0 {
                    parts.push(count(n, one, many, false));
                }
            }
            let note = match (parts.is_empty(), c.found_any()) {
                (_, false) => "no matches".to_string(),
                (true, true) => "every match is in your library".to_string(),
                (false, true) => parts.join(" · "),
            };
            (note, muted)
        }
    }
}
