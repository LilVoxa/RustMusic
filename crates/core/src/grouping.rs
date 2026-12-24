//! Grouping tracks into albums and artists, and searching them.
//!
//! * Tracks are ordered by path.
//! * Tracks without an album tag belong to no album.
//! * Within one folder, an album-artist tag on any track of an album name is the album artist
//!   of every track of that folder with that album name.
//! * A track with an album artist belongs to the album identified by album name and album
//!   artist, compared case-insensitively, across folders (a two-disc album in `CD1` and `CD2`
//!   stays one album).
//! * A track without one belongs to the album identified by album name and folder, so a
//!   compilation folder without album-artist tags stays one album.
//! * The tracks of an album are ordered by disc, track number, then title. Albums are ordered
//!   by artist, then name.
//! * An artist is a track-artist or album-artist tag, compared case-insensitively. A
//!   `Various Artists` that is only derived for a compilation is not an artist. Artists are
//!   ordered by name.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use crate::models::{Album, Artist, Track};
use crate::text::{comparable, stable_id};

/// Album artist shown when the tracks of an album have no common artist.
pub const VARIOUS_ARTISTS: &str = "Various Artists";

/// Tracks, albums and artists built from scanned tracks.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Library {
    pub tracks: Vec<Arc<Track>>,
    pub albums: Vec<Arc<Album>>,
    pub artists: Vec<Artist>,
}

/// The folder of a track, as text.
fn folder_of(track: &Track) -> String {
    Path::new(&track.path)
        .parent()
        .map(|folder| folder.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The album artist of each track (in the same order): its own album-artist tag, or else the
/// first one carried by a track of the same folder with the same album name. `None` for tracks
/// without an album tag or without any such tag. `tracks` must be in path order.
pub fn effective_album_artists(tracks: &[Arc<Track>]) -> Vec<Option<String>> {
    let mut by_folder: HashMap<(String, String), String> = HashMap::new();
    for track in tracks {
        if let (Some(album), Some(album_artist)) = (&track.album, &track.album_artist) {
            by_folder
                .entry((folder_of(track), comparable(album)))
                .or_insert_with(|| album_artist.clone());
        }
    }
    tracks
        .iter()
        .map(|track| {
            let album = track.album.as_deref()?;
            track.album_artist.clone().or_else(|| {
                by_folder
                    .get(&(folder_of(track), comparable(album)))
                    .cloned()
            })
        })
        .collect()
}

/// The identity of the album a track belongs to, given its effective album artist, or `None`
/// without an album tag: album name and album artist, or album name and folder.
pub fn album_key(track: &Track, album_artist: Option<&str>) -> Option<String> {
    let name = comparable(track.album.as_deref()?);
    Some(match album_artist {
        Some(album_artist) => format!("{name}\u{1f}{}", comparable(album_artist)),
        None => format!("{name}\u{1f}folder\u{1f}{}", folder_of(track)),
    })
}

/// The identity of an artist name.
pub fn artist_key(name: &str) -> String {
    comparable(name)
}

/// The artist shown for an album: the first album-artist tag; otherwise the track artist when
/// all tracks share one (ignoring case); otherwise [`VARIOUS_ARTISTS`].
pub fn album_artist<T: Borrow<Track>>(tracks: &[T]) -> String {
    if let Some(tagged) = tracks
        .iter()
        .find_map(|track| track.borrow().album_artist.clone())
    {
        return tagged;
    }
    let mut artists = tracks.iter().map(|track| track.borrow().artist.as_deref());
    match artists.next().flatten() {
        Some(first)
            if artists
                .all(|other| other.is_some_and(|other| comparable(other) == comparable(first))) =>
        {
            first.to_owned()
        }
        _ => VARIOUS_ARTISTS.to_owned(),
    }
}

fn by_text(a: &str, b: &str) -> Ordering {
    comparable(a).cmp(&comparable(b)).then_with(|| a.cmp(b))
}

fn track_order(a: &Track, b: &Track) -> Ordering {
    a.disc_number
        .unwrap_or(1)
        .cmp(&b.disc_number.unwrap_or(1))
        .then_with(|| {
            a.track_number
                .unwrap_or(u32::MAX)
                .cmp(&b.track_number.unwrap_or(u32::MAX))
        })
        .then_with(|| by_text(&a.title, &b.title))
        .then_with(|| a.path.cmp(&b.path))
}

/// What names are sorted by: without case first, then as written.
fn text_key(text: &str) -> (String, String) {
    (comparable(text), text.to_owned())
}

fn build_album(key: &str, mut tracks: Vec<Arc<Track>>) -> Album {
    // `tracks` is in path order here, so the name comes from the first file by path.
    let name = tracks
        .iter()
        .find_map(|track| track.album.clone())
        .unwrap_or_default();
    let artist = album_artist(&tracks);
    tracks.sort_by(|a, b| track_order(a, b));
    Album {
        id: stable_id(&format!("album:{key}")),
        name,
        artist,
        year: tracks.iter().filter_map(|track| track.year).min(),
        track_count: tracks.len(),
        duration_ms: tracks.iter().filter_map(|track| track.duration_ms).sum(),
        tracks,
    }
}

#[derive(Default)]
struct ArtistEntry {
    name: String,
    track_count: usize,
    album_keys: BTreeSet<String>,
    loose_tracks: Vec<Arc<Track>>,
}

/// Groups tracks into albums and artists. The result does not depend on the input order.
pub fn build(mut tracks: Vec<Track>) -> Library {
    tracks.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    let tracks: Vec<Arc<Track>> = tracks.into_iter().map(Arc::new).collect();

    // Albums.
    let album_artists = effective_album_artists(&tracks);
    let keys: Vec<Option<String>> = tracks
        .iter()
        .zip(&album_artists)
        .map(|(track, album_artist)| album_key(track, album_artist.as_deref()))
        .collect();
    let mut album_tracks: HashMap<String, Vec<Arc<Track>>> = HashMap::new();
    for (track, key) in tracks.iter().zip(&keys) {
        if let Some(key) = key {
            album_tracks
                .entry(key.clone())
                .or_default()
                .push(Arc::clone(track));
        }
    }
    let mut albums: Vec<(String, Arc<Album>)> = album_tracks
        .into_iter()
        .map(|(key, tracks)| {
            let album = Arc::new(build_album(&key, tracks));
            (key, album)
        })
        .collect();
    albums.sort_by_cached_key(|(_, album)| {
        (
            text_key(&album.artist),
            text_key(&album.name),
            album.id.clone(),
        )
    });
    let album_places: HashMap<&str, usize> = albums
        .iter()
        .enumerate()
        .map(|(place, (key, _))| (key.as_str(), place))
        .collect();

    // Artists: track artists, and the album-artist tags of the albums. A `Various Artists`
    // derived for a compilation without tags is not one.
    let mut artists: HashMap<String, ArtistEntry> = HashMap::new();
    for ((track, album), album_artist) in tracks.iter().zip(&keys).zip(&album_artists) {
        if let Some(name) = &track.artist {
            let entry = artists
                .entry(artist_key(name))
                .or_insert_with(|| ArtistEntry {
                    name: name.clone(),
                    ..ArtistEntry::default()
                });
            entry.track_count += 1;
            match album {
                Some(key) => {
                    entry.album_keys.insert(key.clone());
                }
                None => entry.loose_tracks.push(Arc::clone(track)),
            }
        }
        if let (Some(name), Some(key)) = (album_artist, album) {
            artists
                .entry(artist_key(name))
                .or_insert_with(|| ArtistEntry {
                    name: name.clone(),
                    ..ArtistEntry::default()
                })
                .album_keys
                .insert(key.clone());
        }
    }
    let mut artists: Vec<Artist> = artists
        .into_iter()
        .map(|(key, entry)| {
            let mut places: Vec<usize> = entry
                .album_keys
                .iter()
                .filter_map(|key| album_places.get(key.as_str()).copied())
                .collect();
            places.sort_unstable();
            let artist_albums: Vec<Arc<Album>> = places
                .into_iter()
                .filter_map(|place| albums.get(place))
                .map(|(_, album)| Arc::clone(album))
                .collect();
            Artist {
                id: stable_id(&format!("artist:{key}")),
                name: entry.name,
                track_count: entry.track_count,
                album_count: artist_albums.len(),
                albums: artist_albums,
                loose_tracks: entry.loose_tracks,
            }
        })
        .collect();
    artists.sort_by_cached_key(|artist| (text_key(&artist.name), artist.id.clone()));

    Library {
        tracks,
        albums: albums.into_iter().map(|(_, album)| album).collect(),
        artists,
    }
}

/// The tracks, albums and artists matching a search text.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub tracks: Vec<Arc<Track>>,
    pub albums: Vec<Arc<Album>>,
    pub artists: Vec<Artist>,
}

fn matches(field: Option<&str>, needle: &str) -> bool {
    field.is_some_and(|text| {
        if text.is_ascii() {
            needle.is_ascii() && contains_plain(text.as_bytes(), needle.as_bytes())
        } else {
            comparable(text).contains(needle)
        }
    })
}

/// `comparable(text).contains(needle)` for ASCII text, without making a new string: a search
/// asks this of every name in the library at each letter typed.
fn contains_plain(text: &[u8], needle: &[u8]) -> bool {
    // What `char::is_whitespace` says of ASCII; `u8::is_ascii_whitespace` leaves out one.
    let space = |byte: u8| matches!(byte, b' ' | 0x09..=0x0d);
    // The bytes of the comparable form from `start` on: lower case, runs of spaces as one.
    let matches_from = |start: usize| {
        let mut rest = text.iter().skip(start).copied().peekable();
        needle.iter().all(|&wanted| {
            let Some(byte) = rest.next() else {
                return false;
            };
            if !space(byte) {
                return byte.to_ascii_lowercase() == wanted;
            }
            while rest.next_if(|&next| space(next)).is_some() {}
            // Spaces at the end are not part of the comparable form.
            wanted == b' ' && rest.peek().is_some()
        })
    };
    let Some(&first) = needle.first() else {
        return true;
    };
    text.iter()
        .enumerate()
        .any(|(start, byte)| byte.to_ascii_lowercase() == first && matches_from(start))
}

impl Library {
    /// Case-insensitive search: tracks by title, artist, album and album artist; albums by name
    /// and artist; artists by name. The order of the library is kept.
    pub fn search(&self, query: &str) -> SearchResult {
        let needle = comparable(query);
        if needle.is_empty() {
            return SearchResult::default();
        }
        SearchResult {
            tracks: self
                .tracks
                .iter()
                .filter(|track| {
                    matches(Some(&track.title), &needle)
                        || matches(track.artist.as_deref(), &needle)
                        || matches(track.album.as_deref(), &needle)
                        || matches(track.album_artist.as_deref(), &needle)
                })
                .cloned()
                .collect(),
            albums: self
                .albums
                .iter()
                .filter(|album| {
                    matches(Some(&album.name), &needle) || matches(Some(&album.artist), &needle)
                })
                .cloned()
                .collect(),
            artists: self
                .artists
                .iter()
                .filter(|artist| matches(Some(&artist.name), &needle))
                .cloned()
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_searched_like_any_other() {
        let texts = [
            "",
            " ",
            "Daft Punk",
            "  Daft \t  Punk  ",
            "a a b",
            "aab",
            "AC/DC\u{b}Live",
            "x ",
            " x",
            "a  b  c",
        ];
        let needles = [
            "daft",
            "daft punk",
            "t p",
            "punk",
            "punk x",
            "a b",
            "aab",
            "ab",
            "dc live",
            "x",
            "a b c",
            "b c",
            "c",
        ];
        for text in texts {
            for needle in needles {
                assert_eq!(
                    matches(Some(text), needle),
                    comparable(text).contains(needle),
                    "{needle:?} in {text:?}"
                );
            }
        }
        assert!(!matches(Some("Echo"), "écho"));
        assert!(matches(Some("ÉCHO  Park"), "écho park"));
    }
    use crate::library::{FileInfo, track_from};
    use std::path::Path;

    struct Spec<'a> {
        path: &'a str,
        title: &'a str,
        artist: Option<&'a str>,
        album: Option<&'a str>,
        album_artist: Option<&'a str>,
        number: Option<u32>,
        disc: Option<u32>,
    }

    fn spec(path: &str) -> Spec<'_> {
        Spec {
            path,
            title: "",
            artist: None,
            album: None,
            album_artist: None,
            number: None,
            disc: None,
        }
    }

    fn track(spec: Spec<'_>) -> Track {
        let info = FileInfo {
            title: Some(spec.title.to_owned()).filter(|title| !title.is_empty()),
            artist: spec.artist.map(str::to_owned),
            album: spec.album.map(str::to_owned),
            album_artist: spec.album_artist.map(str::to_owned),
            track_number: spec.number,
            disc_number: spec.disc,
            duration_ms: Some(1000),
            year: Some(2001),
            ..FileInfo::default()
        };
        track_from(Path::new(spec.path), 10, &info)
    }

    fn sample() -> Vec<Track> {
        vec![
            track(Spec {
                title: "Digital Love",
                artist: Some("Daft Punk"),
                album: Some("Discovery"),
                number: Some(3),
                ..spec("/m/dp/b.mp3")
            }),
            track(Spec {
                title: "One More Time",
                artist: Some("daft punk"),
                album: Some("DISCOVERY"),
                number: Some(1),
                ..spec("/m/dp/z.mp3")
            }),
            track(Spec {
                title: "Song A",
                artist: Some("Artist A"),
                album: Some("Hits"),
                album_artist: Some("Various Artists"),
                number: Some(1),
                ..spec("/m/hits/1.mp3")
            }),
            track(Spec {
                title: "Song B",
                artist: Some("Artist B"),
                album: Some("Hits"),
                album_artist: Some("various artists"),
                number: Some(2),
                ..spec("/m/hits/2.mp3")
            }),
            track(Spec {
                title: "Loose",
                artist: Some("Artist A"),
                ..spec("/m/loose.mp3")
            }),
            track(spec("/m/untagged.mp3")),
            track(Spec {
                title: "Demo 2",
                album: Some("Demos"),
                disc: Some(2),
                number: Some(1),
                ..spec("/m/demos/a.mp3")
            }),
            track(Spec {
                title: "Demo 1",
                album: Some("Demos"),
                disc: Some(1),
                number: Some(5),
                ..spec("/m/demos/b.mp3")
            }),
        ]
    }

    fn names<T>(items: &[T], name: impl Fn(&T) -> &str) -> Vec<&str> {
        items.iter().map(name).collect()
    }

    #[test]
    fn tracks_are_ordered_by_path() {
        let library = build(sample());
        assert_eq!(
            names(&library.tracks, |t| t.path.as_str()),
            [
                "/m/demos/a.mp3",
                "/m/demos/b.mp3",
                "/m/dp/b.mp3",
                "/m/dp/z.mp3",
                "/m/hits/1.mp3",
                "/m/hits/2.mp3",
                "/m/loose.mp3",
                "/m/untagged.mp3"
            ]
        );
        assert_eq!(library.tracks[7].title, "untagged");
    }

    #[test]
    fn albums_are_identified_by_name_and_artist_ignoring_case() {
        let library = build(sample());
        assert_eq!(
            names(&library.albums, |a| a.name.as_str()),
            ["Discovery", "Demos", "Hits"]
        );
        let discovery = &library.albums[0];
        assert_eq!(discovery.artist, "Daft Punk");
        assert_eq!(discovery.track_count, 2);
        assert_eq!(discovery.duration_ms, 2000);
        assert_eq!(discovery.year, Some(2001));
        assert_eq!(
            names(&discovery.tracks, |t| t.title.as_str()),
            ["One More Time", "Digital Love"]
        );
        assert_eq!(
            discovery.id,
            stable_id("album:discovery\u{1f}folder\u{1f}/m/dp"),
            "no album-artist tag: name and folder"
        );
    }

    #[test]
    fn album_artists_follow_the_tags() {
        let library = build(sample());
        let hits = &library.albums[2];
        assert_eq!(hits.artist, "Various Artists", "the album-artist tag");
        assert_eq!(hits.track_count, 2, "both tracks despite different artists");
        let demos = &library.albums[1];
        assert_eq!(demos.artist, VARIOUS_ARTISTS, "no common artist");
        assert_eq!(
            names(&demos.tracks, |t| t.title.as_str()),
            ["Demo 1", "Demo 2"],
            "disc before track number"
        );
    }

    #[test]
    fn album_artist_rule() {
        let a = track(Spec {
            artist: Some("A"),
            album: Some("X"),
            ..spec("/1.mp3")
        });
        let a_upper = track(Spec {
            artist: Some("a"),
            album: Some("X"),
            ..spec("/2.mp3")
        });
        let b = track(Spec {
            artist: Some("B"),
            album: Some("X"),
            ..spec("/3.mp3")
        });
        let tagged = track(Spec {
            artist: Some("B"),
            album: Some("X"),
            album_artist: Some("Band"),
            ..spec("/4.mp3")
        });
        let anonymous = track(Spec {
            album: Some("X"),
            ..spec("/5.mp3")
        });
        assert_eq!(album_artist(&[a.clone(), a_upper]), "A");
        assert_eq!(album_artist(&[a.clone(), b.clone()]), VARIOUS_ARTISTS);
        assert_eq!(album_artist(&[a.clone(), tagged]), "Band");
        assert_eq!(album_artist(&[a, anonymous.clone()]), VARIOUS_ARTISTS);
        assert_eq!(album_artist(&[anonymous]), VARIOUS_ARTISTS);
    }

    #[test]
    fn tracks_without_an_album_tag_belong_to_no_album() {
        let library = build(sample());
        let in_albums: usize = library.albums.iter().map(|a| a.track_count).sum();
        assert_eq!(in_albums, 6);
        assert!(library.albums.iter().all(|album| {
            album
                .tracks
                .iter()
                .all(|t| t.path != "/m/loose.mp3" && t.path != "/m/untagged.mp3")
        }));
    }

    #[test]
    fn artists_list_their_albums_and_loose_tracks() {
        let library = build(sample());
        assert_eq!(
            names(&library.artists, |a| a.name.as_str()),
            ["Artist A", "Artist B", "Daft Punk", "Various Artists"]
        );
        let artist_a = &library.artists[0];
        assert_eq!(artist_a.track_count, 2);
        assert_eq!(artist_a.album_count, 1);
        assert_eq!(names(&artist_a.albums, |a| a.name.as_str()), ["Hits"]);
        assert_eq!(
            names(&artist_a.loose_tracks, |t| t.title.as_str()),
            ["Loose"]
        );
        let daft = &library.artists[2];
        assert_eq!(daft.track_count, 2, "names compared without case");
        assert_eq!(names(&daft.albums, |a| a.name.as_str()), ["Discovery"]);
        assert!(daft.loose_tracks.is_empty());
        let various = &library.artists[3];
        assert_eq!(various.track_count, 0, "only an album artist");
        assert_eq!(names(&various.albums, |a| a.name.as_str()), ["Hits"]);
        assert_eq!(artist_a.id, stable_id("artist:artist a"));
    }

    fn on(path: &str, title: &str, artist: &str, album: &str, number: u32) -> Track {
        track(Spec {
            title,
            artist: Some(artist),
            album: Some(album),
            number: Some(number),
            ..spec(path)
        })
    }

    #[test]
    fn a_compilation_folder_without_album_artist_tags_is_one_album() {
        let library = build(vec![
            on("/m/mix/3.mp3", "Third", "Artist C", "Summer Mix", 3),
            on("/m/mix/1.mp3", "First", "Artist A", "Summer Mix", 1),
            on("/m/mix/2.mp3", "Second", "Artist B", "summer mix", 2),
        ]);
        assert_eq!(library.albums.len(), 1);
        let mix = &library.albums[0];
        assert_eq!(mix.name, "Summer Mix");
        assert_eq!(mix.artist, VARIOUS_ARTISTS);
        assert_eq!(
            names(&mix.tracks, |t| t.title.as_str()),
            ["First", "Second", "Third"]
        );
        assert_eq!(
            mix.id,
            stable_id("album:summer mix\u{1f}folder\u{1f}/m/mix")
        );
        assert_eq!(
            names(&library.artists, |a| a.name.as_str()),
            ["Artist A", "Artist B", "Artist C"],
            "a derived Various Artists is not an artist"
        );
        for artist in &library.artists {
            assert_eq!(names(&artist.albums, |a| a.name.as_str()), ["Summer Mix"]);
        }
    }

    #[test]
    fn folders_with_the_same_album_name_and_no_tags_stay_apart() {
        let library = build(vec![
            on("/m/a/1.mp3", "One", "Band", "Live", 1),
            on("/m/b/1.mp3", "Uno", "Band", "Live", 1),
        ]);
        assert_eq!(library.albums.len(), 2);
        assert!(library.albums.iter().all(|album| album.artist == "Band"));
        assert_eq!(library.artists.len(), 1);
        assert_eq!(library.artists[0].album_count, 2);
    }

    #[test]
    fn one_album_artist_tag_covers_its_folder() {
        let tagged = track(Spec {
            title: "Tagged",
            artist: Some("Artist A"),
            album: Some("Hits"),
            album_artist: Some("DJ Mix"),
            number: Some(2),
            ..spec("/m/hits/2.mp3")
        });
        let library = build(vec![
            on("/m/hits/1.mp3", "Untagged", "Artist B", "Hits", 1),
            tagged,
            on("/m/other/1.mp3", "Elsewhere", "Artist C", "Hits", 1),
        ]);
        let names_and_artists: Vec<(&str, &str)> = library
            .albums
            .iter()
            .map(|a| (a.name.as_str(), a.artist.as_str()))
            .collect();
        assert_eq!(
            names_and_artists,
            [("Hits", "Artist C"), ("Hits", "DJ Mix")]
        );
        let mix = &library.albums[1];
        assert_eq!(
            names(&mix.tracks, |t| t.title.as_str()),
            ["Untagged", "Tagged"]
        );
        assert_eq!(mix.id, stable_id("album:hits\u{1f}dj mix"));
        assert_eq!(
            names(&library.artists, |a| a.name.as_str()),
            ["Artist A", "Artist B", "Artist C", "DJ Mix"]
        );
    }

    #[test]
    fn an_album_artist_joins_discs_in_different_folders() {
        let disc = |path, title, disc: u32, number: u32| {
            track(Spec {
                title,
                artist: Some("Band"),
                album: Some("Double"),
                album_artist: Some("Band"),
                disc: Some(disc),
                number: Some(number),
                ..spec(path)
            })
        };
        let library = build(vec![
            disc("/m/double/CD2/1.mp3", "Disc two", 2, 1),
            disc("/m/double/CD1/1.mp3", "Disc one", 1, 1),
            disc("/m/double/CD1/2.mp3", "Disc one again", 1, 2),
        ]);
        assert_eq!(library.albums.len(), 1);
        assert_eq!(
            names(&library.albums[0].tracks, |t| t.title.as_str()),
            ["Disc one", "Disc one again", "Disc two"]
        );
    }

    #[test]
    fn grouping_does_not_depend_on_input_order() {
        let mut reversed = sample();
        reversed.reverse();
        assert_eq!(build(sample()), build(reversed));
    }

    #[test]
    fn empty_input_gives_an_empty_library() {
        assert_eq!(build(Vec::new()), Library::default());
    }

    #[test]
    fn search_matches_titles_artists_and_albums_without_case() {
        let library = build(sample());
        let result = library.search("DAFT");
        assert_eq!(result.tracks.len(), 2);
        assert_eq!(names(&result.albums, |a| a.name.as_str()), ["Discovery"]);
        assert_eq!(names(&result.artists, |a| a.name.as_str()), ["Daft Punk"]);

        let result = library.search("disco");
        assert_eq!(result.tracks.len(), 2, "by album");
        assert_eq!(result.albums.len(), 1);
        assert!(result.artists.is_empty());

        let result = library.search("song  b");
        assert_eq!(names(&result.tracks, |t| t.title.as_str()), ["Song B"]);

        let result = library.search("various");
        assert_eq!(result.tracks.len(), 2, "by album artist");
        assert_eq!(result.albums.len(), 2, "Hits and Demos");
        assert_eq!(result.artists.len(), 1);

        assert_eq!(library.search("nothing like this"), SearchResult::default());
        assert_eq!(library.search("   "), SearchResult::default());
    }
}
