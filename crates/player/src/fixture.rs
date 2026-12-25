//! A small generated music library: WAV files with real tags and generated cover images. The
//! self-test (`rustmusic --self-test`), the tests and the screenshots use it; it never touches
//! the listener's own music.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use image::{ImageFormat, Rgb, RgbImage};
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::{Accessor, ItemKey, TagExt};
use lofty::tag::{Tag, TagType};

/// Sample rate of the generated files: low, so that long tracks stay small.
const SAMPLE_RATE: u32 = 1000;

/// One generated track.
#[derive(Debug, Clone, Copy)]
pub struct TrackSpec<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    /// Empty for a track without an album.
    pub album: &'a str,
    pub album_artist: Option<&'a str>,
    pub number: u32,
    pub year: u32,
    pub genre: &'a str,
    pub seconds: u32,
    /// An image embedded in the tags.
    pub picture: Option<&'a [u8]>,
}

/// A silent 8-bit mono PCM WAV file of the given length.
pub fn wav_bytes(seconds: u32) -> Vec<u8> {
    let data_len = SAMPLE_RATE.saturating_mul(seconds);
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes()); // bytes per second
    bytes.extend_from_slice(&1u16.to_le_bytes()); // block align
    bytes.extend_from_slice(&8u16.to_le_bytes()); // bits per sample
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    // 128 is silence for unsigned 8-bit samples.
    bytes.resize(bytes.len() + data_len as usize, 128);
    bytes
}

/// Writes a WAV file with ID3v2 tags.
pub fn write_track(path: &Path, spec: &TrackSpec<'_>) -> Result<(), String> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    std::fs::write(path, wav_bytes(spec.seconds)).map_err(|error| error.to_string())?;
    let mut tag = Tag::new(TagType::Id3v2);
    tag.set_title(spec.title.to_owned());
    tag.set_artist(spec.artist.to_owned());
    if !spec.album.is_empty() {
        tag.set_album(spec.album.to_owned());
        tag.set_track(spec.number);
    }
    if let Some(album_artist) = spec.album_artist {
        tag.insert_text(ItemKey::AlbumArtist, album_artist.to_owned());
    }
    tag.insert_text(ItemKey::RecordingDate, spec.year.to_string());
    tag.set_genre(spec.genre.to_owned());
    if let Some(picture) = spec.picture {
        tag.push_picture(
            Picture::unchecked(picture.to_vec())
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Png)
                .build(),
        );
    }
    tag.save_to_path(path, WriteOptions::default())
        .map_err(|error| error.to_string())
}

/// A generated square cover: a diagonal gradient between two colours of the given hue, with a
/// pattern chosen by `style`.
pub fn cover_image(hue: f32, style: usize, size: u32) -> RgbImage {
    let base = hsv(hue, 0.82, 0.72);
    let deep = hsv(hue + 40.0, 0.9, 0.18);
    let light = hsv(hue - 25.0, 0.45, 0.98);
    let size_f = size.max(1) as f32;
    RgbImage::from_fn(size, size, |x, y| {
        let (fx, fy) = (x as f32 / size_f, y as f32 / size_f);
        let t = ((fx + fy) / 2.0).clamp(0.0, 1.0);
        let mut colour = mix(base, deep, t);
        let (dx, dy) = (fx - 0.5, fy - 0.5);
        let distance = (dx * dx + dy * dy).sqrt();
        let accent = match style % 6 {
            // Rings.
            0 => ((distance * 18.0).sin() > 0.82) && distance < 0.42,
            // A sun over a horizon.
            1 => (fx - 0.5).hypot(fy - 0.42) < 0.2 || (fy > 0.68 && ((fy * 40.0).sin() > 0.3)),
            // Stripes.
            2 => ((fx * 3.0 + fy * 9.0) * 3.0).sin() > 0.9,
            // A disc.
            3 => distance < 0.3 && distance > 0.08,
            // A grid of dots.
            4 => {
                let (cx, cy) = ((fx * 6.0).fract() - 0.5, (fy * 6.0).fract() - 0.5);
                cx.hypot(cy) < 0.18 + 0.12 * fy
            }
            // Waves.
            _ => ((fy * 22.0 + (fx * 9.0).sin() * 1.6).sin()) > 0.86,
        };
        if accent {
            colour = mix(colour, light, 0.75);
        }
        Rgb(colour)
    })
}

/// A cover image encoded in `format` (PNG or JPEG).
pub fn cover_bytes(
    hue: f32,
    style: usize,
    size: u32,
    format: ImageFormat,
) -> Result<Vec<u8>, String> {
    let mut bytes = Cursor::new(Vec::new());
    cover_image(hue, style, size)
        .write_to(&mut bytes, format)
        .map_err(|error| error.to_string())?;
    Ok(bytes.into_inner())
}

fn hsv(hue: f32, saturation: f32, value: f32) -> [u8; 3] {
    let hue = hue.rem_euclid(360.0) / 60.0;
    let chroma = value * saturation;
    let x = chroma * (1.0 - (hue % 2.0 - 1.0).abs());
    let (r, g, b) = match hue as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let m = value - chroma;
    [to_byte(r + m), to_byte(g + m), to_byte(b + m)]
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let channel = |x: u8, y: u8| to_byte((f32::from(x) * (1.0 - t) + f32::from(y) * t) / 255.0);
    let ([ar, ag, ab], [br, bg, bb]) = (a, b);
    [channel(ar, br), channel(ag, bg), channel(ab, bb)]
}

fn to_byte(value: f32) -> u8 {
    // A float-to-integer `as` saturates.
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Where an album's cover comes from in the fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoverSource {
    /// `cover.png` next to the tracks.
    FolderPng,
    /// `folder.jpg` next to the tracks.
    FolderJpeg,
    /// A picture embedded in the first track.
    Embedded,
    /// No cover at all.
    None,
}

struct AlbumSpec {
    folder: &'static str,
    name: &'static str,
    artist: &'static str,
    album_artist: Option<&'static str>,
    year: u32,
    genre: &'static str,
    cover: CoverSource,
    hue: f32,
    /// The day its files were added (written), counted from [`ADDED_EPOCH`]: a larger number is
    /// newer.
    added_day: u64,
    /// Track titles; a title may name its own artist as `title|artist`.
    tracks: &'static [&'static str],
}

const ALBUMS: &[AlbumSpec] = &[
    AlbumSpec {
        folder: "Aurora Fields/Northern Lights",
        name: "Northern Lights",
        artist: "Aurora Fields",
        album_artist: Some("Aurora Fields"),
        year: 2019,
        genre: "Ambient",
        cover: CoverSource::FolderPng,
        hue: 190.0,
        added_day: 8,
        tracks: &[
            "Polar Night",
            "Glass Harbour",
            "Snowfield",
            "Lanterns",
            "Afterglow",
        ],
    },
    AlbumSpec {
        folder: "The Velvet Hours/Midnight Avenue",
        name: "Midnight Avenue",
        artist: "The Velvet Hours",
        album_artist: Some("The Velvet Hours"),
        year: 2021,
        genre: "Soul",
        cover: CoverSource::Embedded,
        hue: 330.0,
        added_day: 12,
        tracks: &["Neon Rain", "Slow Dance", "Taxi Lights", "Last Call"],
    },
    AlbumSpec {
        folder: "Hikari Sakamoto/Tokyo no Yoru",
        name: "東京の夜",
        artist: "坂本 光",
        album_artist: Some("坂本 光"),
        year: 2018,
        genre: "City Pop",
        cover: CoverSource::FolderJpeg,
        hue: 260.0,
        added_day: 11,
        tracks: &["夜明けの街", "雨の渋谷", "Summer Breeze", "月の光"],
    },
    AlbumSpec {
        folder: "Lena Marlowe/Paper Boats",
        name: "Paper Boats",
        artist: "Lena Marlowe",
        album_artist: None,
        year: 2016,
        genre: "Folk",
        cover: CoverSource::FolderPng,
        hue: 35.0,
        added_day: 4,
        tracks: &[
            "River Song",
            "Paper Boats",
            "Old Oak",
            "Kitchen Radio",
            "Home Again",
        ],
    },
    AlbumSpec {
        folder: "Ansambl Vostok/Sibirskiy Veter",
        name: "Сибирский ветер",
        artist: "Ансамбль Восток",
        album_artist: Some("Ансамбль Восток"),
        year: 2015,
        genre: "Folk",
        cover: CoverSource::Embedded,
        hue: 210.0,
        added_day: 2,
        tracks: &["Тайга", "Байкал", "Зимняя дорога"],
    },
    AlbumSpec {
        folder: "Sunset Drive/Golden Hour",
        name: "Golden Hour",
        artist: "Sunset Drive",
        album_artist: Some("Sunset Drive"),
        year: 2020,
        genre: "Synthwave",
        cover: CoverSource::FolderPng,
        hue: 15.0,
        added_day: 9,
        tracks: &["Coastline", "Palm Shadows", "Overdrive", "Golden Hour"],
    },
    AlbumSpec {
        folder: "Kim Haneul/Seoul-ui Bom",
        name: "서울의 봄",
        artist: "김하늘",
        album_artist: Some("김하늘"),
        year: 2023,
        genre: "Indie",
        cover: CoverSource::Embedded,
        hue: 140.0,
        added_day: 6,
        tracks: &["봄비", "한강", "Firefly"],
    },
    AlbumSpec {
        folder: "Nikos Pappas/Elliniko Kalokairi",
        name: "Ελληνικό Καλοκαίρι",
        artist: "Νίκος Παππάς",
        album_artist: Some("Νίκος Παππάς"),
        year: 2017,
        genre: "Laïko",
        cover: CoverSource::FolderPng,
        hue: 200.0,
        added_day: 3,
        tracks: &["Θάλασσα", "Μελτέμι", "Αστέρια"],
    },
    AlbumSpec {
        folder: "Compilations/Blue Monday Sessions",
        name: "Blue Monday Sessions",
        artist: "Various Artists",
        album_artist: Some("Various Artists"),
        year: 2014,
        genre: "Jazz",
        cover: CoverSource::FolderJpeg,
        hue: 225.0,
        added_day: 10,
        tracks: &[
            "Blue in Green|Miles Ahead Quartet",
            "Night Owl|June Carver",
            "Smoke Rings|The Basement Trio",
            "Late Train|June Carver",
        ],
    },
    AlbumSpec {
        folder: "Lahakat HaYam/Shirim MeHaYam",
        name: "שירים מהים",
        artist: "להקת הים",
        album_artist: Some("להקת הים"),
        year: 2012,
        genre: "Pop",
        cover: CoverSource::Embedded,
        hue: 175.0,
        added_day: 1,
        tracks: &["גלים", "חוף", "Sea Glass"],
    },
    AlbumSpec {
        folder: "Amira Haddad/Desert Bloom",
        name: "Desert Bloom",
        artist: "Amira Haddad",
        album_artist: Some("Amira Haddad"),
        year: 2022,
        genre: "World",
        cover: CoverSource::FolderPng,
        hue: 28.0,
        added_day: 7,
        tracks: &["ليالي القمر", "Sandstorm", "Oasis", "Bloom"],
    },
    AlbumSpec {
        folder: "Neon Bloom/Electric Garden",
        name: "Electric Garden",
        artist: "Neon Bloom",
        album_artist: Some("Neon Bloom"),
        year: 2024,
        genre: "Electronic",
        cover: CoverSource::None,
        hue: 290.0,
        added_day: 5,
        tracks: &["Photosynthesis", "Static Petals", "Voltage"],
    },
];

/// Loose tracks (no album): title and artist.
const LOOSE: &[(&str, &str)] = &[
    ("Demo Take 3", "Aurora Fields"),
    ("Voice Memo", "Lena Marlowe"),
];

/// What was generated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureSummary {
    pub albums: usize,
    pub tracks: usize,
    /// Files that look like audio but are not, so the library lists them as unreadable.
    pub broken: usize,
    /// One track of the first album, for tests.
    pub first_track: PathBuf,
}

/// The day the fixture's files were "added" from: 1 January 2026, 00:00 UTC, in seconds since the
/// Unix epoch. Every generated file gets an explicit modification time after it, so that the
/// "recently added" order is the same on every run.
pub const ADDED_EPOCH: u64 = 1_767_225_600;

/// The albums from the most recently added to the oldest, for tests.
pub const RECENTLY_ADDED: [&str; 4] = [
    "Midnight Avenue",
    "東京の夜",
    "Blue Monday Sessions",
    "Golden Hour",
];

/// The name of the first album, for tests.
pub const FIRST_ALBUM: &str = "Northern Lights";
/// The name of the album that has no cover, for tests.
pub const ALBUM_WITHOUT_COVER: &str = "Electric Garden";

/// Sets the modification time of `path` to noon of day `day` after [`ADDED_EPOCH`], less
/// `earlier` seconds.
fn set_added(path: &Path, day: u64, earlier: u64) -> Result<(), String> {
    let seconds = (ADDED_EPOCH + day * 86_400 + 43_200).saturating_sub(earlier);
    let time = UNIX_EPOCH + Duration::from_secs(seconds);
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(time))
        .map_err(|error| format!("cannot set the time of {}: {error}", path.display()))
}

/// Writes the fixture library into `root`. With `realistic_lengths`, tracks last a few minutes
/// (about 20 MB in all); otherwise one or two seconds each.
pub fn write_library(root: &Path, realistic_lengths: bool) -> Result<FixtureSummary, String> {
    let mut tracks = 0;
    let mut serial: u32 = 0;
    let length = |serial: u32| {
        if realistic_lengths {
            150 + (serial * 37) % 170
        } else {
            1 + serial % 2
        }
    };
    let mut first_track = None;
    for (index, album) in ALBUMS.iter().enumerate() {
        let folder = root.join(album.folder);
        let picture = match album.cover {
            CoverSource::Embedded => Some(cover_bytes(album.hue, index, 300, ImageFormat::Png)?),
            CoverSource::FolderPng => {
                let bytes = cover_bytes(album.hue, index, 300, ImageFormat::Png)?;
                std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
                std::fs::write(folder.join("cover.png"), bytes)
                    .map_err(|error| error.to_string())?;
                None
            }
            CoverSource::FolderJpeg => {
                let bytes = cover_bytes(album.hue, index, 300, ImageFormat::Jpeg)?;
                std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
                std::fs::write(folder.join("folder.jpg"), bytes)
                    .map_err(|error| error.to_string())?;
                None
            }
            CoverSource::None => None,
        };
        for (number, entry) in album.tracks.iter().enumerate() {
            let (title, artist) = entry.split_once('|').unwrap_or((*entry, album.artist));
            let number = u32::try_from(number).unwrap_or(0) + 1;
            serial += 1;
            let path = folder.join(format!("{number:02}.wav"));
            write_track(
                &path,
                &TrackSpec {
                    title,
                    artist,
                    album: album.name,
                    album_artist: album.album_artist,
                    number,
                    year: album.year,
                    genre: album.genre,
                    seconds: length(serial),
                    picture: if number == 1 {
                        picture.as_deref()
                    } else {
                        None
                    },
                },
            )?;
            // Within an album the first track is the newest, so that a list of recent tracks
            // reads in album order.
            set_added(&path, album.added_day, u64::from(number))?;
            first_track.get_or_insert(path);
            tracks += 1;
        }
    }
    for &(title, artist) in LOOSE {
        serial += 1;
        let path = root.join("Singles").join(format!("{title}.wav"));
        write_track(
            &path,
            &TrackSpec {
                title,
                artist,
                album: "",
                album_artist: None,
                number: 0,
                year: 2024,
                genre: "Demo",
                seconds: length(serial),
                picture: None,
            },
        )?;
        set_added(&path, 0, u64::from(serial))?;
        tracks += 1;
    }
    let broken = root.join("Singles").join("damaged download.mp3");
    std::fs::write(&broken, b"this file is not audio").map_err(|error| error.to_string())?;
    set_added(&broken, 0, 0)?;
    Ok(FixtureSummary {
        albums: ALBUMS.len(),
        tracks,
        broken: 1,
        first_track: first_track.ok_or("the fixture has no tracks")?,
    })
}

/// The album of [`write_long_album`].
pub const LONG_ALBUM: &str = "Night Shift";
/// Its tracks.
const LONG_ALBUM_TRACKS: &[&str] = &[
    "Clocking In",
    "Fluorescent",
    "Vending Machine",
    "Second Coffee",
    "Loading Dock",
    "Quiet Floor",
    "Security Round",
    "3 A.M.",
    "Break Room Radio",
    "Forklift Waltz",
    "Night Bus",
    "Empty Car Park",
    "Dawn Patrol",
    "Shift Change",
    "Clocking Out",
    "Morning, Finally",
];

/// Writes one more album into `root`, long enough (16 tracks) for its page to scroll in a
/// usual window, for the screenshots and the tests of scrolling. Its files are older than the
/// other albums'. Returns the number of tracks written.
pub fn write_long_album(root: &Path, realistic_lengths: bool) -> Result<usize, String> {
    let folder = root.join("Harbour Lights").join(LONG_ALBUM);
    let bytes = cover_bytes(285.0, ALBUMS.len(), 300, ImageFormat::Png)?;
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    std::fs::write(folder.join("cover.png"), bytes).map_err(|error| error.to_string())?;
    for (index, title) in LONG_ALBUM_TRACKS.iter().enumerate() {
        let number = u32::try_from(index).unwrap_or(0) + 1;
        let path = folder.join(format!("{number:02}.wav"));
        write_track(
            &path,
            &TrackSpec {
                title,
                artist: "Harbour Lights",
                album: LONG_ALBUM,
                album_artist: Some("Harbour Lights"),
                number,
                year: 2012,
                genre: "Chillout",
                seconds: if realistic_lengths {
                    150 + (number * 29) % 160
                } else {
                    1
                },
                picture: None,
            },
        )?;
        set_added(&path, 1, u64::from(number))?;
    }
    Ok(LONG_ALBUM_TRACKS.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustmusic_core::grouping;
    use rustmusic_core::library::{TagCache, scan, tracks_and_skipped};

    #[test]
    fn the_fixture_is_a_real_library() {
        let dir = tempfile::tempdir().unwrap();
        let summary = write_library(dir.path(), false).unwrap();
        let files = scan(dir.path(), &TagCache::new(1000)).unwrap();
        let (tracks, skipped) = tracks_and_skipped(&files);
        assert_eq!(tracks.len(), summary.tracks);
        assert_eq!(skipped.len(), summary.broken);
        let library = grouping::build(tracks);
        assert_eq!(library.albums.len(), summary.albums);
        let first = library
            .albums
            .iter()
            .find(|album| album.name == FIRST_ALBUM)
            .unwrap();
        assert_eq!(first.artist, "Aurora Fields");
        assert_eq!(first.year, Some(2019));
        assert_eq!(first.track_count, 5);
        assert_eq!(first.tracks[0].title, "Polar Night");
        assert!(first.tracks[0].duration_ms.unwrap() >= 1000);
        let compilation = library
            .albums
            .iter()
            .find(|album| album.name == "Blue Monday Sessions")
            .unwrap();
        assert_eq!(compilation.artist, "Various Artists");
        assert!(
            library
                .artists
                .iter()
                .any(|artist| artist.name == "坂本 光")
        );
        let embedded = &library
            .albums
            .iter()
            .find(|album| album.name == "Midnight Avenue")
            .unwrap()
            .tracks[0];
        let cover = rustmusic_core::covers::embedded_cover(Path::new(&embedded.path)).unwrap();
        assert_eq!(cover.content_type, "image/png");
    }

    #[test]
    fn realistic_lengths_last_minutes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        write_track(
            &path,
            &TrackSpec {
                title: "Long",
                artist: "Artist",
                album: "Album",
                album_artist: None,
                number: 1,
                year: 2000,
                genre: "Test",
                seconds: 200,
                picture: None,
            },
        )
        .unwrap();
        let info = rustmusic_core::library::read_info(&path).unwrap();
        assert_eq!(info.duration_ms, Some(200_000));
        assert_eq!(info.title.as_deref(), Some("Long"));
        assert_eq!(info.year, Some(2000));
    }

    #[test]
    fn covers_are_real_images() {
        let png = cover_bytes(10.0, 1, 64, ImageFormat::Png).unwrap();
        let jpeg = cover_bytes(10.0, 2, 64, ImageFormat::Jpeg).unwrap();
        assert_eq!(
            rustmusic_core::covers::sniff_image_type(&png),
            Some("image/png")
        );
        assert_eq!(
            rustmusic_core::covers::sniff_image_type(&jpeg),
            Some("image/jpeg")
        );
        assert_ne!(cover_image(10.0, 0, 16), cover_image(200.0, 0, 16));
    }
}
