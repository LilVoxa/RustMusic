//! Sorting and filtering for the views, kept apart from drawing so they can be tested.

use std::borrow::Borrow;
use std::cmp::Ordering;

use rustmusic_core::grouping::{Library, SearchResult};
use rustmusic_core::models::Track;
use rustmusic_core::text::{comparable, normalize};

/// Longest search text, in characters, like the server's `/search`.
pub const MAX_QUERY_CHARS: usize = 200;

/// A column of the tracks table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackColumn {
    Title,
    Artist,
    Album,
    Duration,
}

impl TrackColumn {
    pub const ALL: [Self; 4] = [Self::Title, Self::Artist, Self::Album, Self::Duration];

    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Artist => "Artist",
            Self::Album => "Album",
            Self::Duration => "Duration",
        }
    }
}

/// How the tracks table is sorted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackSort {
    pub column: TrackColumn,
    pub ascending: bool,
}

impl Default for TrackSort {
    fn default() -> Self {
        Self {
            column: TrackColumn::Artist,
            ascending: true,
        }
    }
}

impl TrackSort {
    /// The sort after a click on `column`: the same column reverses the direction, another
    /// column sorts by it in ascending order.
    pub fn clicked(self, column: TrackColumn) -> Self {
        if column == self.column {
            Self {
                column,
                ascending: !self.ascending,
            }
        } else {
            Self {
                column,
                ascending: true,
            }
        }
    }
}

/// The artist shown for a track: its artist, or else its album artist.
pub fn track_artist(track: &Track) -> &str {
    track
        .artist
        .as_deref()
        .or(track.album_artist.as_deref())
        .unwrap_or("")
}

/// Sort keys of one track, computed once.
struct Keys {
    title: String,
    artist: String,
    album: String,
    disc: u32,
    number: u32,
    duration: u64,
}

impl Keys {
    fn of(track: &Track) -> Self {
        Self {
            title: comparable(&track.title),
            artist: comparable(track_artist(track)),
            album: comparable(track.album.as_deref().unwrap_or("")),
            disc: track.disc_number.unwrap_or(1),
            number: track.track_number.unwrap_or(u32::MAX),
            duration: track.duration_ms.unwrap_or(0),
        }
    }

    /// The order within an album: disc, number, title.
    fn album_order(&self, other: &Self) -> Ordering {
        self.disc
            .cmp(&other.disc)
            .then(self.number.cmp(&other.number))
            .then_with(|| self.title.cmp(&other.title))
    }
}

/// The indexes of `tracks` in the order of `sort`. Ties are broken by artist, album, disc,
/// track number and title, then by the original order, so the result is stable. Text is
/// compared without case.
pub fn sorted_indices<T: Borrow<Track>>(tracks: &[T], sort: TrackSort) -> Vec<usize> {
    let keys: Vec<Keys> = tracks
        .iter()
        .map(|track| Keys::of(track.borrow()))
        .collect();
    let mut order: Vec<usize> = (0..tracks.len()).collect();
    order.sort_by(|&a, &b| {
        let (Some(ka), Some(kb)) = (keys.get(a), keys.get(b)) else {
            return Ordering::Equal;
        };
        let by_artist = || {
            ka.artist
                .cmp(&kb.artist)
                .then_with(|| ka.album.cmp(&kb.album))
                .then_with(|| ka.album_order(kb))
        };
        let primary = match sort.column {
            TrackColumn::Title => ka.title.cmp(&kb.title),
            TrackColumn::Artist => ka.artist.cmp(&kb.artist),
            TrackColumn::Album => ka.album.cmp(&kb.album).then_with(|| ka.album_order(kb)),
            TrackColumn::Duration => ka.duration.cmp(&kb.duration),
        };
        let primary = if sort.ascending {
            primary
        } else {
            primary.reverse()
        };
        primary.then_with(by_artist).then(a.cmp(&b))
    });
    order
}

/// The search text as it is matched: spaces collapsed, at most [`MAX_QUERY_CHARS`] characters.
pub fn clean_query(query: &str) -> String {
    normalize(query).chars().take(MAX_QUERY_CHARS).collect()
}

/// The tracks, albums and artists matching `query`, with the server's `/search` rule (each
/// text field compared without case, as a substring). An empty query matches nothing.
pub fn search(library: &Library, query: &str) -> SearchResult {
    library.search(&clean_query(query))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustmusic_core::grouping;
    use rustmusic_core::library::{FileInfo, track_from};
    use std::path::Path;

    fn track(path: &str, title: &str, artist: &str, album: &str, number: u32, ms: u64) -> Track {
        let info = FileInfo {
            title: Some(title.to_owned()),
            artist: Some(artist.to_owned()).filter(|a| !a.is_empty()),
            album: Some(album.to_owned()).filter(|a| !a.is_empty()),
            track_number: Some(number),
            duration_ms: Some(ms),
            ..FileInfo::default()
        };
        track_from(Path::new(path), 1, &info)
    }

    fn sample() -> Vec<Track> {
        vec![
            track("/m/1.mp3", "beta", "Zed", "Second", 2, 300_000),
            track("/m/2.mp3", "Alpha", "zed", "Second", 1, 100_000),
            track("/m/3.mp3", "Gamma", "Abba", "First", 1, 200_000),
            track("/m/4.mp3", "alpha", "", "", 1, 200_000),
        ]
    }

    fn titles(tracks: &[Track], order: &[usize]) -> Vec<String> {
        order.iter().map(|&i| tracks[i].title.clone()).collect()
    }

    #[test]
    fn tracks_sort_by_each_column_without_case() {
        let tracks = sample();
        let by = |column, ascending| {
            titles(
                &tracks,
                &sorted_indices(&tracks, TrackSort { column, ascending }),
            )
        };
        assert_eq!(
            by(TrackColumn::Title, true),
            ["alpha", "Alpha", "beta", "Gamma"]
        );
        assert_eq!(
            by(TrackColumn::Title, false),
            ["Gamma", "beta", "alpha", "Alpha"],
            "ties keep the artist order"
        );
        assert_eq!(
            by(TrackColumn::Artist, true),
            ["alpha", "Gamma", "Alpha", "beta"],
            "no artist first, then by album and track number"
        );
        assert_eq!(
            by(TrackColumn::Album, true),
            ["alpha", "Gamma", "Alpha", "beta"]
        );
        assert_eq!(
            by(TrackColumn::Duration, true),
            ["Alpha", "alpha", "Gamma", "beta"]
        );
        assert_eq!(
            by(TrackColumn::Duration, false),
            ["beta", "alpha", "Gamma", "Alpha"]
        );
    }

    #[test]
    fn clicking_a_column_sorts_or_reverses() {
        let sort = TrackSort::default();
        assert_eq!(sort.column, TrackColumn::Artist);
        let reversed = sort.clicked(TrackColumn::Artist);
        assert!(!reversed.ascending);
        let by_title = reversed.clicked(TrackColumn::Title);
        assert_eq!(
            by_title,
            TrackSort {
                column: TrackColumn::Title,
                ascending: true
            }
        );
        assert_eq!(
            TrackColumn::ALL.map(TrackColumn::label),
            ["Title", "Artist", "Album", "Duration"]
        );
    }

    #[test]
    fn sorting_an_empty_list_gives_nothing() {
        assert!(sorted_indices::<Track>(&[], TrackSort::default()).is_empty());
    }

    #[test]
    fn search_uses_the_server_rule() {
        let library = grouping::build(sample());
        let found = search(&library, "  ZED ");
        assert_eq!(found.tracks.len(), 2);
        assert_eq!(found.artists.len(), 1);
        assert_eq!(found.albums.len(), 1);
        let found = search(&library, "alph");
        assert_eq!(found.tracks.len(), 2, "substring of titles");
        assert!(found.albums.is_empty());
        assert_eq!(search(&library, "   "), SearchResult::default());
        assert_eq!(search(&library, "nothing"), SearchResult::default());
        assert_eq!(clean_query(&"x".repeat(500)).len(), MAX_QUERY_CHARS);
        assert_eq!(clean_query(" a   b "), "a b");
    }

    #[test]
    fn the_shown_artist_falls_back_to_the_album_artist() {
        let mut t = track("/m/a.mp3", "t", "", "Album", 1, 1);
        assert_eq!(track_artist(&t), "");
        t.album_artist = Some("Band".to_owned());
        assert_eq!(track_artist(&t), "Band");
        t.artist = Some("Singer".to_owned());
        assert_eq!(track_artist(&t), "Singer");
    }
}
