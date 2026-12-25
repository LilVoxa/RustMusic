//! The library objects, and objects answered to clients as JSON (`snake_case` field names).
//!
//! Tracks and albums are shared through `Arc`, so a large library holds each one once. The
//! server writes their JSON itself and adds the addresses of its routes.

use std::sync::Arc;
use std::time::SystemTime;

use serde::Serialize;

use crate::text::{Id, Text};

/// One audio file with its tags and audio properties.
///
/// Tag fields are `null` when the tag is missing; `title` falls back to the file name without
/// its extension. Audio properties are `null` when the file does not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub id: Id,
    pub path: Text,
    pub title: Text,
    pub artist: Option<Text>,
    pub album: Option<Text>,
    pub album_artist: Option<Text>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<u32>,
    pub genre: Option<Text>,
    pub duration_ms: Option<u64>,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u8>,
    /// Lower-case file extension, such as `flac`.
    pub format: Text,
    pub size_bytes: u64,
    /// When the file was last modified, when the system says.
    pub modified: Option<SystemTime>,
}

/// An album: tracks sharing an album name and album artist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub year: Option<u32>,
    pub track_count: usize,
    pub duration_ms: u64,
    pub tracks: Vec<Arc<Track>>,
}

/// An artist: a track artist or album artist name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artist {
    pub id: String,
    pub name: String,
    pub track_count: usize,
    pub album_count: usize,
    pub albums: Vec<Arc<Album>>,
    pub loose_tracks: Vec<Arc<Track>>,
}

/// An audio file that could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}

/// Details of a track found on MusicBrainz, answered by `GET /lookup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrackDetails {
    /// Always `musicbrainz`.
    pub source: String,
    pub recording_id: String,
    pub title: String,
    pub length_ms: Option<u64>,
    pub artists: Vec<CreditedArtist>,
    pub first_release_date: Option<String>,
    pub releases: Vec<ReleaseSummary>,
    /// Address of the recording's page on musicbrainz.org.
    pub url: String,
}

/// An artist credited on a MusicBrainz recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreditedArtist {
    pub id: String,
    pub name: String,
}

/// A MusicBrainz release that contains the recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseSummary {
    pub id: String,
    pub title: String,
    pub date: Option<String>,
    pub country: Option<String>,
    pub release_group_id: Option<String>,
    pub release_group_type: Option<String>,
}
