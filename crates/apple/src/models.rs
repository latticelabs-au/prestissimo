//! The shapes the rest of prestissimo works with. Field meanings are fixed: other crates build on them.

use serde::{Deserialize, Serialize};

/// What Apple's `contentRating` says of a song or an album: `"explicit"`, `"clean"` (an edited
/// version of something that has an explicit one), or no rating at all (anything else, or none).
/// Three values, not a flag: a clean edit is told apart from a song that never had explicit
/// content, so the player can leave either out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContentRating {
    /// No rating, or one the player does not read.
    #[default]
    None,
    Explicit,
    Clean,
}

impl ContentRating {
    /// The rating a `contentRating` text names: `"explicit"` and `"clean"` in any case, anything
    /// else none.
    pub fn from_apple(text: &str) -> ContentRating {
        if text.eq_ignore_ascii_case("explicit") {
            ContentRating::Explicit
        } else if text.eq_ignore_ascii_case("clean") {
            ContentRating::Clean
        } else {
            ContentRating::None
        }
    }

    /// The number the library keeps it as (0 none, 1 explicit, 2 clean).
    pub fn code(self) -> u8 {
        match self {
            ContentRating::None => 0,
            ContentRating::Explicit => 1,
            ContentRating::Clean => 2,
        }
    }

    /// The rating a number kept by [`ContentRating::code`] stands for; none for any other number.
    pub fn from_code(code: i64) -> ContentRating {
        match code {
            1 => ContentRating::Explicit,
            2 => ContentRating::Clean,
            _ => ContentRating::None,
        }
    }

    pub fn is_explicit(self) -> bool {
        self == ContentRating::Explicit
    }

    pub fn is_clean(self) -> bool {
        self == ContentRating::Clean
    }
}

/// A song, from the catalogue or the user's library.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Song {
    /// Catalogue id, the one playback uses (`salableAdamId`). None when the track is not playable
    /// from the catalogue (an upload, or not available in this storefront).
    pub catalog_id: Option<String>,
    /// Library id (`i.xxxx`) when the song is in the user's library.
    pub library_id: Option<String>,
    pub name: String,
    pub artist: String,
    pub album: String,
    pub album_artist: Option<String>,
    pub duration_ms: u32,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<u16>,
    pub genre: Option<String>,
    /// Artwork URL template with `{w}` and `{h}` placeholders.
    pub artwork: Option<String>,
    /// Apple's content rating: explicit, clean (an edited version) or none.
    pub rating: ContentRating,
    /// ISO 8601, when added to the library.
    pub date_added: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Album {
    pub catalog_id: Option<String>,
    pub library_id: Option<String>,
    pub name: String,
    pub artist: String,
    pub year: Option<u16>,
    pub track_count: Option<u32>,
    pub artwork: Option<String>,
    /// Apple's content rating of the album's edition: explicit, clean or none.
    pub rating: ContentRating,
    pub date_added: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Artist {
    pub catalog_id: Option<String>,
    pub library_id: Option<String>,
    pub name: String,
    pub artwork: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    /// `p.xxxx` for library playlists.
    pub library_id: Option<String>,
    /// `pl.xxxx` for catalogue (editorial or shared) playlists.
    pub catalog_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub curator: Option<String>,
    pub artwork: Option<String>,
    pub track_count: Option<u32>,
    pub last_modified: Option<String>,
    pub can_edit: bool,
}

/// One line of lyrics; `start_ms` is None for unsynced lyrics.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LyricLine {
    pub start_ms: Option<u32>,
    pub end_ms: Option<u32>,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResults {
    pub songs: Vec<Song>,
    pub albums: Vec<Album>,
    pub artists: Vec<Artist>,
    pub playlists: Vec<Playlist>,
}
