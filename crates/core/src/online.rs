//! Online extras: MusicBrainz searches and front covers from the Cover Art Archive.
//!
//! Neither service needs a key or an account. Only artist, album and title text is sent.
//!
//! * One shared HTTP client with short timeouts and the User-Agent MusicBrainz asks for, and a
//!   copy of it that does not follow redirects, for asking whether a cover exists.
//! * At most one MusicBrainz request per second for the whole program, enforced by one shared
//!   [`RateLimiter`]. A request that would wait in its queue for more than [`MAX_QUEUE_WAIT`]
//!   gives up instead. A 503 answer ("slow down") pauses the queue and is not retried.
//! * After a network failure (no connection or a timeout), online requests are skipped for
//!   [`OFFLINE_PAUSE`], so an offline computer does not wait on every request.
//! * Search results, fetched images and lookups are cached in memory, bounded, with an expiry.
//!   Nothing is written to disk.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_LENGTH, HeaderMap, RETRY_AFTER};
use reqwest::{StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use tokio::time::Instant;

use crate::cache::TtlCache;
use crate::covers::{CoverImage, sniff_image_type};
use crate::models::{CreditedArtist, ReleaseSummary, TrackDetails};
use crate::text::{cache_key, contains_words, folded};

/// User-Agent sent with every request, in the form MusicBrainz asks for.
pub const USER_AGENT: &str = concat!(
    "RustMusic/",
    env!("CARGO_PKG_VERSION"),
    " ( https://github.com/notneedles/RustMusic )"
);
/// Time allowed to open a connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
/// Time allowed for a whole request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Time allowed for asking the Cover Art Archive whether a cover exists (its first answer,
/// without following the redirect to the picture).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Smallest interval between two MusicBrainz requests.
pub const MUSICBRAINZ_INTERVAL: Duration = Duration::from_secs(1);
/// Longest wait in the MusicBrainz queue before a request gives up.
pub const MAX_QUEUE_WAIT: Duration = Duration::from_secs(15);
/// How long online requests are skipped after a network failure.
pub const OFFLINE_PAUSE: Duration = Duration::from_secs(60);
/// How long the MusicBrainz queue pauses after a 503 answer without `Retry-After`.
pub const SLOW_DOWN_PAUSE: Duration = Duration::from_secs(5);
/// Longest pause taken over from a `Retry-After` header.
pub const MAX_SLOW_DOWN_PAUSE: Duration = Duration::from_secs(60);
/// Largest cover image accepted from the Cover Art Archive.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Largest MusicBrainz answer accepted.
pub const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;
/// Number of results asked from a MusicBrainz search.
pub const SEARCH_LIMIT: &str = "10";
/// Number of releases listed in a lookup answer.
pub const MAX_RELEASES: usize = 5;
/// Size of the cover image fetched from the Cover Art Archive (a thumbnail size it offers).
pub const COVER_SIZE: &str = "front-500";

/// Entries and lifetimes of the caches.
pub mod limits {
    use std::time::Duration;

    pub const RELEASE_GROUP_ENTRIES: usize = 4096;
    pub const IMAGE_ENTRIES: usize = 256;
    pub const IMAGE_BYTES: u64 = 64 * 1024 * 1024;
    pub const LOOKUP_ENTRIES: usize = 2048;
    /// Lifetime of something found.
    pub const FOUND_TTL: Duration = Duration::from_secs(24 * 60 * 60);
    /// Lifetime of "not found".
    pub const NOT_FOUND_TTL: Duration = Duration::from_secs(60 * 60);
}

/// An online request that could not be answered: the service could not be reached, refused
/// the request, answered something unreadable, or the queue was too long. Never cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("online lookup unavailable")]
pub struct Unavailable;

/// Lets at most one request start per interval, for the whole program. A caller reserves the
/// next free slot and waits for it; when that slot is more than `max_wait` away, the caller
/// gives up without reserving anything.
#[derive(Debug)]
pub struct RateLimiter {
    interval: Duration,
    max_wait: Duration,
    next_free: Mutex<Option<Instant>>,
}

impl RateLimiter {
    pub fn new(interval: Duration, max_wait: Duration) -> Self {
        Self {
            interval,
            max_wait,
            next_free: Mutex::new(None),
        }
    }

    /// Reserves the next slot at time `now` and returns how long to wait for it, or `None`
    /// when the wait would be longer than `max_wait`.
    pub fn reserve_at(&self, now: Instant) -> Option<Duration> {
        let mut next_free = self
            .next_free
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let start = next_free.map_or(now, |next| next.max(now));
        let wait = start.saturating_duration_since(now);
        if wait > self.max_wait {
            return None;
        }
        *next_free = Some(start + self.interval);
        Some(wait)
    }

    /// Waits for a slot. Returns `false` when the queue is too long.
    pub async fn acquire(&self) -> bool {
        match self.reserve_at(Instant::now()) {
            Some(wait) => {
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                }
                true
            }
            None => false,
        }
    }

    /// Makes the next slot start no earlier than `pause` after `now`.
    pub fn pause_at(&self, now: Instant, pause: Duration) {
        let mut next_free = self
            .next_free
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let until = now + pause;
        if next_free.is_none_or(|next| next < until) {
            *next_free = Some(until);
        }
    }
}

/// Remembers a network failure for a while.
#[derive(Debug)]
struct Backoff {
    pause: Duration,
    until: Mutex<Option<Instant>>,
}

impl Backoff {
    fn new(pause: Duration) -> Self {
        Self {
            pause,
            until: Mutex::new(None),
        }
    }

    fn is_active(&self) -> bool {
        let until = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        until.is_some_and(|until| Instant::now() < until)
    }

    fn trip(&self) {
        *self.until.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Instant::now() + self.pause);
    }
}

/// Escapes the characters that have a meaning in a Lucene query, so the text is searched
/// literally.
pub fn lucene_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '+' | '-'
                | '&'
                | '|'
                | '!'
                | '('
                | ')'
                | '{'
                | '}'
                | '['
                | ']'
                | '^'
                | '"'
                | '~'
                | '*'
                | '?'
                | ':'
                | '\\'
                | '/'
        ) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// Whether `id` looks like a MusicBrainz id (a UUID in its usual text form).
pub fn is_mbid(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(index, c)| match index {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Deserialises `null` as the type's default value.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// One name of a MusicBrainz artist credit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Credit {
    /// The name as credited.
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub joinphrase: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub artist: CreditArtist,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct CreditArtist {
    #[serde(default, deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ReleaseGroupSearch {
    #[serde(
        rename = "release-groups",
        default,
        deserialize_with = "null_as_default"
    )]
    pub release_groups: Vec<ReleaseGroupHit>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ReleaseGroupHit {
    #[serde(default, deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub title: String,
    #[serde(
        rename = "artist-credit",
        default,
        deserialize_with = "null_as_default"
    )]
    pub artist_credit: Vec<Credit>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RecordingSearch {
    #[serde(default, deserialize_with = "null_as_default")]
    pub recordings: Vec<RecordingHit>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RecordingHit {
    #[serde(default, deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub title: String,
    #[serde(default)]
    pub length: Option<u64>,
    #[serde(
        rename = "artist-credit",
        default,
        deserialize_with = "null_as_default"
    )]
    pub artist_credit: Vec<Credit>,
    #[serde(rename = "first-release-date", default)]
    pub first_release_date: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub releases: Vec<ReleaseHit>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ReleaseHit {
    #[serde(default, deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub title: String,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(rename = "release-group", default)]
    pub release_group: Option<ReleaseGroupRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ReleaseGroupRef {
    #[serde(default, deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(rename = "primary-type", default)]
    pub primary_type: Option<String>,
}

/// Whether the tagged artist matches a MusicBrainz artist credit, ignoring case and
/// punctuation: the whole credit (with its join phrases) or one credited artist is the tagged
/// artist or is contained in it as whole words (`"Daft Punk & Friends"` contains
/// `"Daft Punk"`).
pub fn artist_matches(tagged: &str, credit: &[Credit]) -> bool {
    let tagged = folded(tagged);
    if tagged.is_empty() {
        return false;
    }
    let whole: String = credit
        .iter()
        .map(|part| {
            let name = if part.name.is_empty() {
                &part.artist.name
            } else {
                &part.name
            };
            format!("{name}{}", part.joinphrase)
        })
        .collect();
    std::iter::once(whole)
        .chain(credit.iter().map(|part| part.name.clone()))
        .chain(credit.iter().map(|part| part.artist.name.clone()))
        .map(|candidate| folded(&candidate))
        .any(|candidate| !candidate.is_empty() && contains_words(&tagged, &candidate))
}

/// Whether two titles are the same, ignoring case and punctuation.
pub fn same_title(a: &str, b: &str) -> bool {
    let a = folded(a);
    !a.is_empty() && a == folded(b)
}

/// Removes one trailing bracketed part: `"One More Time (Radio Edit)"` gives
/// `"One More Time"`.
fn without_trailing_brackets(title: &str) -> &str {
    let trimmed = title.trim_end();
    for (open, close) in [('(', ')'), ('[', ']')] {
        if trimmed.ends_with(close)
            && let Some(start) = trimmed.rfind(open)
            && start > 0
            && let Some(head) = trimmed.get(..start)
        {
            return head.trim_end();
        }
    }
    trimmed
}

/// Whether a recording title matches the tagged title: the same, or the same once a trailing
/// bracketed part of the tagged title is removed.
pub fn title_matches(tagged: &str, candidate: &str) -> bool {
    same_title(tagged, candidate) || same_title(without_trailing_brackets(tagged), candidate)
}

/// The first release group that is confidently the tagged album: the same title (ignoring
/// case and punctuation) and a matching artist.
pub fn best_release_group<'a>(
    artist: &str,
    album: &str,
    hits: &'a [ReleaseGroupHit],
) -> Option<&'a ReleaseGroupHit> {
    hits.iter().find(|hit| {
        is_mbid(&hit.id)
            && same_title(&hit.title, album)
            && artist_matches(artist, &hit.artist_credit)
    })
}

/// Most release groups asked for a front cover in each step of [`OnlineClient::try_cover_url`].
pub const MAX_COVER_TRIES: usize = 5;

/// What a cover's web address is looked up for: a track, with its album when tagged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverQuery<'a> {
    /// The album's artist (or the track's artist), for the album search.
    pub album_artist: &'a str,
    pub album: Option<&'a str>,
    /// The track's artist and title, for the recording search.
    pub artist: &'a str,
    pub title: &'a str,
}

/// How a cover's address was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundBy {
    /// Through the album's release groups.
    Album,
    /// Through the recording's releases.
    Recording,
}

/// The web address of a front cover in the Cover Art Archive, and how it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverAddress {
    pub url: String,
    pub found_by: FoundBy,
}

/// Every release group that is confidently the tagged album (same title, matching artist), in
/// MusicBrainz's order, without repeats.
pub fn matching_release_groups(artist: &str, album: &str, hits: &[ReleaseGroupHit]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for hit in hits {
        if is_mbid(&hit.id)
            && same_title(&hit.title, album)
            && artist_matches(artist, &hit.artist_credit)
            && !ids.contains(&hit.id)
        {
            ids.push(hit.id.clone());
        }
    }
    ids
}

/// The release groups of the releases of every recording that confidently is the tagged title
/// by the tagged artist, in MusicBrainz's order, without repeats.
pub fn release_groups_of_recordings(
    artist: &str,
    title: &str,
    hits: &[RecordingHit],
) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for hit in hits.iter().filter(|hit| {
        is_mbid(&hit.id)
            && title_matches(title, &hit.title)
            && artist_matches(artist, &hit.artist_credit)
    }) {
        for release in &hit.releases {
            if let Some(group) = &release.release_group
                && is_mbid(&group.id)
                && !ids.contains(&group.id)
            {
                ids.push(group.id.clone());
            }
        }
    }
    ids
}

/// The best recording that confidently matches the tagged artist and title. Among those, one
/// on a release named like the tagged album is preferred; otherwise MusicBrainz's order (best
/// score first) is kept.
pub fn best_recording<'a>(
    artist: &str,
    title: &str,
    album: Option<&str>,
    hits: &'a [RecordingHit],
) -> Option<&'a RecordingHit> {
    let mut confident = hits.iter().filter(|hit| {
        is_mbid(&hit.id)
            && title_matches(title, &hit.title)
            && artist_matches(artist, &hit.artist_credit)
    });
    let on_album = |hit: &&RecordingHit| {
        album.is_some_and(|album| {
            hit.releases
                .iter()
                .any(|release| same_title(&release.title, album))
        })
    };
    confident
        .clone()
        .find(on_album)
        .or_else(|| confident.next())
}

fn non_empty(value: Option<&String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty()).cloned()
}

/// The answer of `GET /lookup` for a recording.
pub fn track_details(hit: &RecordingHit, album: Option<&str>) -> TrackDetails {
    let mut releases: Vec<&ReleaseHit> = hit.releases.iter().collect();
    if let Some(album) = album {
        // Releases named like the tagged album first; the order is otherwise kept.
        releases.sort_by_key(|release| !same_title(&release.title, album));
    }
    TrackDetails {
        source: "musicbrainz".to_owned(),
        recording_id: hit.id.clone(),
        title: hit.title.clone(),
        length_ms: hit.length.filter(|length| *length > 0),
        artists: hit
            .artist_credit
            .iter()
            .map(|part| CreditedArtist {
                id: part.artist.id.clone(),
                name: if part.name.is_empty() {
                    part.artist.name.clone()
                } else {
                    part.name.clone()
                },
            })
            .collect(),
        first_release_date: non_empty(hit.first_release_date.as_ref()),
        releases: releases
            .into_iter()
            .take(MAX_RELEASES)
            .map(|release| ReleaseSummary {
                id: release.id.clone(),
                title: release.title.clone(),
                date: non_empty(release.date.as_ref()),
                country: non_empty(release.country.as_ref()),
                release_group_id: release
                    .release_group
                    .as_ref()
                    .map(|group| group.id.clone())
                    .filter(|id| !id.is_empty()),
                release_group_type: release
                    .release_group
                    .as_ref()
                    .and_then(|group| non_empty(group.primary_type.as_ref())),
            })
            .collect(),
        url: format!("https://musicbrainz.org/recording/{}", hit.id),
    }
}

/// Appends path segments (percent-encoded) to a base address.
pub fn endpoint(base: &Url, segments: &[&str]) -> Result<Url, Unavailable> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|()| Unavailable)?
        .pop_if_empty()
        .extend(segments);
    Ok(url)
}

/// The pause asked for by a 503 answer, bounded.
pub fn slow_down_pause(headers: &HeaderMap) -> Duration {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(SLOW_DOWN_PAUSE, Duration::from_secs)
        .min(MAX_SLOW_DOWN_PAUSE)
}

/// Client of MusicBrainz and the Cover Art Archive, shared by all workers.
pub struct OnlineClient {
    http: reqwest::Client,
    /// The same client without following redirects, for asking whether a cover exists.
    probe: reqwest::Client,
    musicbrainz_url: Url,
    coverart_url: Url,
    limiter: RateLimiter,
    backoff: Backoff,
    /// Release group id per artist and album, or `None` when there is none.
    release_groups: TtlCache<Option<String>>,
    /// Front cover per release group id, or `None` when it has none.
    images: TtlCache<Option<Arc<CoverImage>>>,
    /// Lookup answer per artist, title and album, or `None` when nothing matched.
    lookups: TtlCache<Option<TrackDetails>>,
}

impl OnlineClient {
    pub fn new(musicbrainz_url: Url, coverart_url: Url) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        let probe = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(PROBE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            http,
            probe,
            musicbrainz_url,
            coverart_url,
            limiter: RateLimiter::new(MUSICBRAINZ_INTERVAL, MAX_QUEUE_WAIT),
            backoff: Backoff::new(OFFLINE_PAUSE),
            release_groups: TtlCache::new(limits::RELEASE_GROUP_ENTRIES),
            images: TtlCache::with_max_weight(limits::IMAGE_ENTRIES, limits::IMAGE_BYTES),
            lookups: TtlCache::new(limits::LOOKUP_ENTRIES),
        })
    }

    /// The same client keeping at most `max_bytes` of downloaded covers in memory. The player
    /// keeps its covers on disk itself, so it passes 0; "no cover" answers are still kept.
    #[must_use]
    pub fn with_image_cache_bytes(mut self, max_bytes: u64) -> Self {
        self.images = TtlCache::with_max_weight(limits::IMAGE_ENTRIES, max_bytes);
        self
    }

    /// The front cover of the album, from the Cover Art Archive. Every failure gives `None`.
    pub async fn cover(&self, artist: &str, album: &str) -> Option<Arc<CoverImage>> {
        self.try_cover(artist, album).await.ok().flatten()
    }

    /// The release group of the album on MusicBrainz, remembered for a while: `Ok(None)` when
    /// none matches confidently.
    async fn release_group(
        &self,
        artist: &str,
        album: &str,
    ) -> Result<Option<String>, Unavailable> {
        let key = cache_key(&[artist, album]);
        if let Some(cached) = self.release_groups.get(&key) {
            return Ok(cached);
        }
        let found = self.find_release_group(artist, album).await?;
        let ttl = if found.is_some() {
            limits::FOUND_TTL
        } else {
            limits::NOT_FOUND_TTL
        };
        self.release_groups.insert(key, found.clone(), ttl);
        Ok(found)
    }

    /// The web address of the front cover of a track's album in the Cover Art Archive (the
    /// 500-pixel thumbnail of a release group), for showing it elsewhere, and how it was found:
    ///
    /// 1. with an `album` title: the release groups that confidently are that album by
    ///    `album_artist`, each in turn (at most [`MAX_COVER_TRIES`]) until one has a front cover;
    /// 2. without one, or when none has a cover: the recordings that confidently are `title` by
    ///    `artist`, and the release groups of their releases, the same way.
    ///
    /// `Ok(None)` when nothing was found, `Err` when the services could not be reached. Whether
    /// a cover exists is asked with a `HEAD` request, so no picture is downloaded.
    pub async fn try_cover_url(
        &self,
        query: &CoverQuery<'_>,
    ) -> Result<Option<CoverAddress>, Unavailable> {
        let mut tried: Vec<String> = Vec::new();
        if let Some(album) = query.album.filter(|album| !album.trim().is_empty()) {
            let search = format!(
                "releasegroup:\"{}\" AND artist:\"{}\"",
                lucene_escape(album),
                lucene_escape(query.album_artist)
            );
            let answer: ReleaseGroupSearch =
                self.musicbrainz_search("release-group", &search).await?;
            let candidates =
                matching_release_groups(query.album_artist, album, &answer.release_groups);
            if let Some(url) = self.first_front_cover(&candidates, &mut tried).await? {
                return Ok(Some(CoverAddress {
                    url,
                    found_by: FoundBy::Album,
                }));
            }
        }
        if !query.title.trim().is_empty() && !query.artist.trim().is_empty() {
            let search = format!(
                "recording:\"{}\" AND artist:\"{}\"",
                lucene_escape(query.title),
                lucene_escape(query.artist)
            );
            let answer: RecordingSearch = self.musicbrainz_search("recording", &search).await?;
            let candidates =
                release_groups_of_recordings(query.artist, query.title, &answer.recordings);
            if let Some(url) = self.first_front_cover(&candidates, &mut tried).await? {
                return Ok(Some(CoverAddress {
                    url,
                    found_by: FoundBy::Recording,
                }));
            }
        }
        Ok(None)
    }

    /// The address of the first of `candidates` (release group IDs, at most
    /// [`MAX_COVER_TRIES`], skipping those in `tried`) that has a front cover.
    async fn first_front_cover(
        &self,
        candidates: &[String],
        tried: &mut Vec<String>,
    ) -> Result<Option<String>, Unavailable> {
        for release_group in candidates
            .iter()
            .filter(|id| !tried.contains(id))
            .take(MAX_COVER_TRIES)
            .cloned()
            .collect::<Vec<_>>()
        {
            tried.push(release_group.clone());
            if let Some(url) = self.front_cover_url(&release_group).await? {
                return Ok(Some(url));
            }
        }
        Ok(None)
    }

    /// The address of the release group's front cover, if the archive has one. The archive
    /// answers a cover it has with a redirect to where the picture is stored; that answer is
    /// enough, so the redirect is not followed (the storage is slow) and the archive's own
    /// address is kept (where the picture is stored changes).
    async fn front_cover_url(&self, release_group: &str) -> Result<Option<String>, Unavailable> {
        const SERVICE: &str = "Cover Art Archive";
        if self.backoff.is_active() {
            return Err(Unavailable);
        }
        let url = endpoint(
            &self.coverart_url,
            &["release-group", release_group, COVER_SIZE],
        )?;
        let response = self
            .probe
            .head(url.clone())
            .send()
            .await
            .map_err(|error| self.network_failure(SERVICE, &error))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let redirect = matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        );
        if !status.is_success() && !redirect {
            log::warn!("{SERVICE} answered {status}");
            return Err(Unavailable);
        }
        Ok(Some(url.to_string()))
    }

    /// The front cover of the album: `Ok(None)` when the services answered that there is
    /// none, `Err` when they could not be reached (so that a caller keeping answers on disk
    /// does not take a network failure for "no cover").
    pub async fn try_cover(
        &self,
        artist: &str,
        album: &str,
    ) -> Result<Option<Arc<CoverImage>>, Unavailable> {
        let Some(release_group) = self.release_group(artist, album).await? else {
            return Ok(None);
        };

        if let Some(cached) = self.images.get(&release_group) {
            return Ok(cached);
        }
        match self.fetch_front_cover(&release_group).await {
            Ok(Some(image)) => {
                let image = Arc::new(image);
                let weight = u64::try_from(image.bytes.len()).unwrap_or(u64::MAX);
                self.images.insert_weighted(
                    release_group,
                    Some(Arc::clone(&image)),
                    limits::FOUND_TTL,
                    weight,
                );
                Ok(Some(image))
            }
            Ok(None) => {
                self.images
                    .insert(release_group, None, limits::NOT_FOUND_TTL);
                Ok(None)
            }
            Err(Unavailable) => Err(Unavailable),
        }
    }

    /// Details of the recording matching the tagged artist and title, `None` when nothing
    /// matches confidently.
    pub async fn lookup(
        &self,
        artist: &str,
        title: &str,
        album: Option<&str>,
    ) -> Result<Option<TrackDetails>, Unavailable> {
        let key = cache_key(&[artist, title, album.unwrap_or("")]);
        if let Some(cached) = self.lookups.get(&key) {
            return Ok(cached);
        }
        let query = format!(
            "recording:\"{}\" AND artist:\"{}\"",
            lucene_escape(title),
            lucene_escape(artist)
        );
        let answer: RecordingSearch = self.musicbrainz_search("recording", &query).await?;
        let details = best_recording(artist, title, album, &answer.recordings)
            .map(|hit| track_details(hit, album));
        let ttl = if details.is_some() {
            limits::FOUND_TTL
        } else {
            limits::NOT_FOUND_TTL
        };
        self.lookups.insert(key, details.clone(), ttl);
        Ok(details)
    }

    async fn find_release_group(
        &self,
        artist: &str,
        album: &str,
    ) -> Result<Option<String>, Unavailable> {
        let query = format!(
            "releasegroup:\"{}\" AND artist:\"{}\"",
            lucene_escape(album),
            lucene_escape(artist)
        );
        let answer: ReleaseGroupSearch = self.musicbrainz_search("release-group", &query).await?;
        Ok(best_release_group(artist, album, &answer.release_groups).map(|hit| hit.id.clone()))
    }

    /// Logs a failed request; a network failure pauses all online requests for a while.
    fn network_failure(&self, service: &str, error: &reqwest::Error) -> Unavailable {
        if error.is_connect() || error.is_timeout() {
            log::warn!(
                "{service} could not be reached ({error}); online extras pause for {} seconds",
                OFFLINE_PAUSE.as_secs()
            );
            self.backoff.trip();
        } else {
            log::warn!("{service} request failed: {error}");
        }
        Unavailable
    }

    /// Reads a whole answer, giving up when it is larger than `max_bytes`. `Ok(None)` means
    /// too large.
    async fn read_body(
        &self,
        service: &str,
        mut response: reqwest::Response,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, Unavailable> {
        let declared = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        if declared.is_some_and(|length| length > max_bytes as u64) {
            return Ok(None);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| self.network_failure(service, &error))?
        {
            if body.len() + chunk.len() > max_bytes {
                return Ok(None);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Some(body))
    }

    /// Sends one search to MusicBrainz through the shared queue and decodes the answer.
    async fn musicbrainz_search<T: DeserializeOwned>(
        &self,
        entity: &str,
        query: &str,
    ) -> Result<T, Unavailable> {
        const SERVICE: &str = "MusicBrainz";
        if self.backoff.is_active() {
            return Err(Unavailable);
        }
        if !self.limiter.acquire().await {
            log::info!("{SERVICE} queue is full, request skipped");
            return Err(Unavailable);
        }
        if self.backoff.is_active() {
            return Err(Unavailable);
        }
        let url = endpoint(&self.musicbrainz_url, &[entity])?;
        log::debug!("{SERVICE} search {entity}: {query}");
        let response = self
            .http
            .get(url)
            .header(ACCEPT, "application/json")
            .query(&[("query", query), ("fmt", "json"), ("limit", SEARCH_LIMIT)])
            .send()
            .await
            .map_err(|error| self.network_failure(SERVICE, &error))?;
        let status = response.status();
        if status == StatusCode::SERVICE_UNAVAILABLE {
            let pause = slow_down_pause(response.headers());
            log::warn!("{SERVICE} asks to slow down; pausing its queue for {pause:?}");
            self.limiter.pause_at(Instant::now(), pause);
            return Err(Unavailable);
        }
        if !status.is_success() {
            log::warn!("{SERVICE} answered {status}");
            return Err(Unavailable);
        }
        let Some(body) = self.read_body(SERVICE, response, MAX_ANSWER_BYTES).await? else {
            log::warn!("{SERVICE} answer is too large");
            return Err(Unavailable);
        };
        serde_json::from_slice(&body).map_err(|error| {
            log::warn!("unexpected {SERVICE} answer: {error}");
            Unavailable
        })
    }

    /// Fetches the front cover of a release group, following the Cover Art Archive's redirect.
    /// `Ok(None)` means there is no usable front cover: none, too large, or not a recognised
    /// image.
    async fn fetch_front_cover(
        &self,
        release_group: &str,
    ) -> Result<Option<CoverImage>, Unavailable> {
        const SERVICE: &str = "Cover Art Archive";
        if self.backoff.is_active() {
            return Err(Unavailable);
        }
        let url = endpoint(
            &self.coverart_url,
            &["release-group", release_group, COVER_SIZE],
        )?;
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| self.network_failure(SERVICE, &error))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            log::warn!("{SERVICE} answered {status}");
            return Err(Unavailable);
        }
        // The declared Content-Type is ignored: only bytes that are a recognised image are
        // served.
        match self.read_body(SERVICE, response, MAX_IMAGE_BYTES).await? {
            Some(bytes) => match sniff_image_type(&bytes) {
                Some(content_type) => Ok(Some(CoverImage {
                    content_type: content_type.to_owned(),
                    bytes,
                })),
                None => {
                    log::warn!("{SERVICE} answered something that is not a recognised image");
                    Ok(None)
                }
            },
            None => {
                log::warn!("{SERVICE} image is larger than {MAX_IMAGE_BYTES} bytes");
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    const SECOND: Duration = Duration::from_secs(1);

    fn credit(names: &[(&str, &str)]) -> Vec<Credit> {
        names
            .iter()
            .map(|(name, joinphrase)| Credit {
                name: (*name).to_owned(),
                joinphrase: (*joinphrase).to_owned(),
                artist: CreditArtist {
                    id: format!("id-{name}"),
                    name: (*name).to_owned(),
                },
            })
            .collect()
    }

    const ID1: &str = "11111111-1111-1111-1111-111111111111";
    const ID2: &str = "22222222-2222-2222-2222-222222222222";
    const ID3: &str = "33333333-3333-3333-3333-333333333333";

    #[test]
    fn lucene_special_characters_are_escaped() {
        assert_eq!(lucene_escape("AC/DC"), r"AC\/DC");
        assert_eq!(
            lucene_escape(r#"a+b-c&&d||e!(f){g}[h]^i"j~k*l?m:n\o"#),
            r#"a\+b\-c\&\&d\|\|e\!\(f\)\{g\}\[h\]\^i\"j\~k\*l\?m\:n\\o"#
        );
        assert_eq!(lucene_escape("Björk Homogenic"), "Björk Homogenic");
    }

    #[test]
    fn mbids_are_checked() {
        assert!(is_mbid("70664047-2545-4e46-b75f-4556f2a7b83e"));
        assert!(!is_mbid("70664047-2545-4e46-b75f-4556f2a7b83"));
        assert!(!is_mbid("70664047x2545-4e46-b75f-4556f2a7b83e"));
        assert!(!is_mbid("../../../../etc/passwd/../../../../x"));
        assert!(!is_mbid(""));
    }

    #[test]
    fn artists_match_when_equal_or_contained() {
        let daft = credit(&[("Daft Punk", "")]);
        assert!(artist_matches("Daft Punk", &daft));
        assert!(artist_matches("daft punk!", &daft));
        assert!(artist_matches("Daft Punk & Friends", &daft));
        assert!(!artist_matches("Punk", &daft));
        assert!(!artist_matches("Daft Punks", &daft));
        assert!(!artist_matches("", &daft));
        assert!(!artist_matches("Daft Punk", &[]));

        let duo = credit(&[("Daft Punk", " feat. "), ("Pharrell Williams", "")]);
        assert!(artist_matches("Daft Punk feat. Pharrell Williams", &duo));
        assert!(artist_matches("Pharrell Williams", &duo));
        assert!(!artist_matches("Nile Rodgers", &duo));
    }

    #[test]
    fn titles_match_ignoring_case_punctuation_and_a_trailing_bracket() {
        assert!(same_title("Discovery", "DISCOVERY"));
        assert!(same_title(
            "Random Access Memories",
            "Random Access Memories."
        ));
        assert!(!same_title("Discovery", "Discovery Live"));
        assert!(!same_title("", ""));
        assert!(title_matches("One More Time (Radio Edit)", "One More Time"));
        assert!(title_matches("One More Time [Remastered]", "one more time"));
        assert!(title_matches("One More Time", "One More Time"));
        assert!(!title_matches("One More", "One More Time"));
        assert!(!title_matches("(Untitled)", ""));
    }

    fn release_group(id: &str, title: &str, artist: &str) -> ReleaseGroupHit {
        ReleaseGroupHit {
            id: id.to_owned(),
            title: title.to_owned(),
            artist_credit: credit(&[(artist, "")]),
        }
    }

    #[test]
    fn only_a_confident_release_group_is_taken() {
        let hits = vec![
            release_group(ID1, "Discovery (Live)", "Daft Punk"),
            release_group(ID2, "Discovery", "Tribute Band"),
            release_group("not-an-id", "Discovery", "Daft Punk"),
            release_group(ID3, "discovery", "Daft Punk"),
        ];
        let found = best_release_group("Daft Punk", "Discovery", &hits).map(|hit| hit.id.as_str());
        assert_eq!(found, Some(ID3));
        assert!(best_release_group("Daft Punk", "Homework", &hits).is_none());
        assert!(best_release_group("Someone", "Discovery", &[]).is_none());
    }

    fn recording(id: &str, title: &str, artist: &str, releases: &[&str]) -> RecordingHit {
        RecordingHit {
            id: id.to_owned(),
            title: title.to_owned(),
            length: Some(320_357),
            artist_credit: credit(&[(artist, "")]),
            first_release_date: Some("2000-11-30".to_owned()),
            releases: releases
                .iter()
                .enumerate()
                .map(|(index, title)| ReleaseHit {
                    id: format!("release-{index}"),
                    title: (*title).to_owned(),
                    date: Some(String::new()),
                    country: Some("FR".to_owned()),
                    release_group: Some(ReleaseGroupRef {
                        id: format!("group-{index}"),
                        primary_type: Some("Album".to_owned()),
                    }),
                })
                .collect(),
        }
    }

    #[test]
    fn the_best_confident_recording_is_taken() {
        let hits = vec![
            recording(ID1, "One More Time", "Tribute Band", &["Covers"]),
            recording(ID2, "One More Time", "Daft Punk", &["One More Time"]),
            recording(ID3, "One More Time", "Daft Punk", &["Hits", "Discovery"]),
        ];
        let pick = |album| {
            best_recording("Daft Punk", "One More Time", album, &hits).map(|hit| hit.id.as_str())
        };
        assert_eq!(pick(None), Some(ID2), "best score first");
        assert_eq!(pick(Some("Discovery")), Some(ID3), "the album is a hint");
        assert_eq!(pick(Some("Unknown")), Some(ID2));
        assert!(best_recording("Daft Punk", "Aerodynamic", None, &hits).is_none());
    }

    #[test]
    fn lookup_answers_are_compact() {
        let hit = recording(ID3, "One More Time", "Daft Punk", &["Hits", "Discovery"]);
        let details = track_details(&hit, Some("discovery"));
        assert_eq!(details.source, "musicbrainz");
        assert_eq!(details.recording_id, ID3);
        assert_eq!(details.length_ms, Some(320_357));
        assert_eq!(details.first_release_date.as_deref(), Some("2000-11-30"));
        assert_eq!(
            details.artists,
            vec![CreditedArtist {
                id: "id-Daft Punk".to_owned(),
                name: "Daft Punk".to_owned()
            }]
        );
        assert_eq!(details.releases.len(), 2);
        assert_eq!(
            details.releases[0].title, "Discovery",
            "the tagged album first"
        );
        assert_eq!(details.releases[0].date, None, "empty dates are null");
        assert_eq!(
            details.releases[0].release_group_type.as_deref(),
            Some("Album")
        );
        assert_eq!(
            details.url,
            format!("https://musicbrainz.org/recording/{ID3}")
        );

        let many: Vec<&str> = vec!["R"; 9];
        let hit = recording(ID3, "T", "A", &many);
        assert_eq!(track_details(&hit, None).releases.len(), MAX_RELEASES);
    }

    #[test]
    fn answers_with_nulls_and_unknown_fields_are_read() {
        let answer: RecordingSearch = serde_json::from_str(
            r#"{"created": "x", "count": 1, "recordings": [{
                "id": "11111111-1111-1111-1111-111111111111", "score": 100, "title": null,
                "length": null, "video": null, "artist-credit": [{"name": "A", "artist": null}],
                "releases": [{"id": "r", "title": "T", "release-group": null, "media": []}]
            }]}"#,
        )
        .unwrap();
        let hit = &answer.recordings[0];
        assert_eq!(hit.title, "");
        assert_eq!(hit.length, None);
        assert_eq!(hit.artist_credit[0].artist, CreditArtist::default());
        assert_eq!(hit.releases[0].release_group, None);
        let empty: ReleaseGroupSearch = serde_json::from_str("{}").unwrap();
        assert!(empty.release_groups.is_empty());
    }

    #[test]
    fn endpoints_encode_segments() {
        let base = Url::parse("https://musicbrainz.org/ws/2").unwrap();
        assert_eq!(
            endpoint(&base, &["release-group"]).unwrap().as_str(),
            "https://musicbrainz.org/ws/2/release-group"
        );
        let root = Url::parse("https://coverartarchive.org").unwrap();
        assert_eq!(
            endpoint(&root, &["release-group", ID1, COVER_SIZE])
                .unwrap()
                .as_str(),
            format!("https://coverartarchive.org/release-group/{ID1}/front-500")
        );
        let with_slash = Url::parse("http://127.0.0.1:9/ws/2/").unwrap();
        assert_eq!(
            endpoint(&with_slash, &["a b", "c/d"]).unwrap().as_str(),
            "http://127.0.0.1:9/ws/2/a%20b/c%2Fd"
        );
    }

    #[test]
    fn slow_down_pauses_are_bounded() {
        let mut headers = HeaderMap::new();
        assert_eq!(slow_down_pause(&headers), SLOW_DOWN_PAUSE);
        headers.insert(RETRY_AFTER, HeaderValue::from_static("3"));
        assert_eq!(slow_down_pause(&headers), Duration::from_secs(3));
        headers.insert(RETRY_AFTER, HeaderValue::from_static("3600"));
        assert_eq!(slow_down_pause(&headers), MAX_SLOW_DOWN_PAUSE);
        headers.insert(RETRY_AFTER, HeaderValue::from_static("soon"));
        assert_eq!(slow_down_pause(&headers), SLOW_DOWN_PAUSE);
    }

    #[test]
    fn the_limiter_spaces_requests_one_interval_apart() {
        let limiter = RateLimiter::new(SECOND, Duration::from_secs(15));
        let start = Instant::now();
        assert_eq!(limiter.reserve_at(start), Some(Duration::ZERO));
        assert_eq!(limiter.reserve_at(start), Some(SECOND));
        assert_eq!(limiter.reserve_at(start), Some(2 * SECOND));
        // Later callers wait less; after a quiet period nobody waits.
        assert_eq!(limiter.reserve_at(start + 2 * SECOND), Some(SECOND));
        assert_eq!(
            limiter.reserve_at(start + 10 * SECOND),
            Some(Duration::ZERO)
        );
        assert_eq!(limiter.reserve_at(start + 10 * SECOND), Some(SECOND));
    }

    #[test]
    fn the_limiter_refuses_waits_longer_than_the_maximum() {
        let limiter = RateLimiter::new(SECOND, Duration::from_secs(3));
        let start = Instant::now();
        for expected in 0..=3 {
            assert_eq!(limiter.reserve_at(start), Some(expected * SECOND));
        }
        assert_eq!(limiter.reserve_at(start), None, "4 seconds is too long");
        assert_eq!(
            limiter.reserve_at(start),
            None,
            "a refusal reserves nothing"
        );
        assert_eq!(limiter.reserve_at(start + SECOND), Some(3 * SECOND));
    }

    #[test]
    fn a_pause_delays_the_next_slot() {
        let limiter = RateLimiter::new(SECOND, Duration::from_secs(15));
        let start = Instant::now();
        limiter.pause_at(start, Duration::from_secs(5));
        assert_eq!(limiter.reserve_at(start), Some(Duration::from_secs(5)));
        limiter.pause_at(start, SECOND);
        assert_eq!(
            limiter.reserve_at(start),
            Some(Duration::from_secs(6)),
            "a shorter pause does not move the queue back"
        );
        limiter.pause_at(start, Duration::from_secs(60));
        assert_eq!(limiter.reserve_at(start), None);
    }

    #[tokio::test(start_paused = true)]
    async fn acquire_lets_one_request_through_per_second() {
        let limiter = Arc::new(RateLimiter::new(SECOND, Duration::from_secs(15)));
        let start = Instant::now();
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let limiter = Arc::clone(&limiter);
            tasks.push(tokio::spawn(async move {
                assert!(limiter.acquire().await);
                Instant::now()
            }));
        }
        let mut times = Vec::new();
        for task in tasks {
            times.push(task.await.unwrap().duration_since(start));
        }
        times.sort();
        assert_eq!(times, [Duration::ZERO, SECOND, 2 * SECOND, 3 * SECOND]);
    }

    #[tokio::test(start_paused = true)]
    async fn backoff_expires() {
        let backoff = Backoff::new(OFFLINE_PAUSE);
        assert!(!backoff.is_active());
        backoff.trip();
        assert!(backoff.is_active());
        tokio::time::advance(OFFLINE_PAUSE + SECOND).await;
        assert!(!backoff.is_active());
    }

    #[test]
    fn every_matching_release_group_is_a_candidate_in_order() {
        let hits = [
            release_group(ID1, "Northern Lights", "Aurora Fields"),
            release_group(ID2, "Northern Lights (Deluxe)", "Aurora Fields"),
            release_group(ID3, "northern lights", "Aurora Fields"),
            release_group(ID1, "Northern Lights", "Aurora Fields"),
            release_group("not-an-id", "Northern Lights", "Aurora Fields"),
        ];
        assert_eq!(
            matching_release_groups("Aurora Fields", "Northern Lights", &hits),
            [ID1.to_owned(), ID3.to_owned()]
        );
        assert!(matching_release_groups("Someone", "Northern Lights", &hits).is_empty());
    }

    #[test]
    fn the_release_groups_of_matching_recordings_are_candidates() {
        let mut ours = recording(
            ID1,
            "POLAR NIGHT",
            "Aurora Fields",
            &["Northern Lights", "Northern Lights (Deluxe)"],
        );
        let mut theirs = recording(ID2, "POLAR NIGHT", "Someone Else", &["Other"]);
        // Release groups with real IDs (the helper gives placeholders, which are refused).
        for (release, id) in ours.releases.iter_mut().zip([ID3, ID1]) {
            release.release_group.as_mut().unwrap().id = id.to_owned();
        }
        theirs.releases[0].release_group.as_mut().unwrap().id = ID2.to_owned();
        let hits = [ours, theirs];
        let found = release_groups_of_recordings("Aurora Fields", "POLAR NIGHT", &hits);
        assert_eq!(found, [ID3.to_owned(), ID1.to_owned()]);
        assert!(release_groups_of_recordings("Aurora Fields", "Another Song", &hits).is_empty());
    }

    mod cover_address {
        use super::super::*;
        use serde_json::{Value, json};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const ARTIST_ID: &str = "44444444-0000-4000-8000-000000000001";

        fn group_id(n: usize) -> String {
            format!("33333333-0000-4000-8000-{n:012}")
        }

        fn groups(count: usize, title: &str) -> Value {
            let groups: Vec<Value> = (1..=count)
                .map(|n| {
                    json!({
                        "id": group_id(n), "score": 100, "title": title, "primary-type": "Album",
                        "artist-credit": [{ "name": "Aurora Fields", "artist": { "id": ARTIST_ID, "name": "Aurora Fields" } }]
                    })
                })
                .collect();
            json!({ "count": count, "offset": 0, "release-groups": groups })
        }

        fn recordings(groups: &[usize]) -> Value {
            let releases: Vec<Value> = groups
                .iter()
                .map(|n| {
                    json!({
                        "id": format!("55555555-0000-4000-8000-{n:012}"), "title": "Northern Lights",
                        "release-group": { "id": group_id(*n), "primary-type": "Album" }
                    })
                })
                .collect();
            json!({ "count": 1, "offset": 0, "recordings": [{
                "id": "66666666-0000-4000-8000-000000000001", "title": "POLAR NIGHT", "score": 100,
                "artist-credit": [{ "name": "Aurora Fields", "artist": { "id": ARTIST_ID, "name": "Aurora Fields" } }],
                "releases": releases
            }] })
        }

        async fn server_with(
            release_groups: Value,
            recording_answer: Value,
            covers: &[usize],
        ) -> MockServer {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/ws/2/release-group"))
                .respond_with(ResponseTemplate::new(200).set_body_json(release_groups))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/ws/2/recording"))
                .respond_with(ResponseTemplate::new(200).set_body_json(recording_answer))
                .mount(&server)
                .await;
            for n in covers {
                Mock::given(method("HEAD"))
                    .and(path(format!(
                        "/caa/release-group/{}/front-500",
                        group_id(*n)
                    )))
                    .respond_with(
                        ResponseTemplate::new(307).insert_header("location", "/image.jpg"),
                    )
                    .mount(&server)
                    .await;
            }
            // The picture itself is not served: following the redirect would find nothing.
            Mock::given(method("HEAD"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            server
        }

        fn client(server: &MockServer) -> OnlineClient {
            let base = Url::parse(&format!("{}/ws/2", server.uri())).unwrap();
            let caa = Url::parse(&format!("{}/caa", server.uri())).unwrap();
            OnlineClient::new(base, caa).unwrap()
        }

        const QUERY: CoverQuery<'static> = CoverQuery {
            album_artist: "Aurora Fields",
            album: Some("Northern Lights"),
            artist: "Aurora Fields",
            title: "POLAR NIGHT",
        };

        async fn requests(server: &MockServer) -> Vec<(String, String)> {
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .map(|request| (request.method.to_string(), request.url.path().to_owned()))
                .collect()
        }

        fn url(server: &MockServer, n: usize) -> String {
            format!(
                "{}/caa/release-group/{}/front-500",
                server.uri(),
                group_id(n)
            )
        }

        #[tokio::test]
        async fn the_second_release_group_is_asked_when_the_first_has_no_cover() {
            let server = server_with(groups(2, "Northern Lights"), recordings(&[]), &[2]).await;
            let found = client(&server).try_cover_url(&QUERY).await.unwrap();
            assert_eq!(
                found,
                Some(CoverAddress {
                    url: url(&server, 2),
                    found_by: FoundBy::Album
                })
            );
            let asked = requests(&server).await;
            assert!(
                asked
                    .iter()
                    .all(|(verb, path)| verb != "GET" || path.starts_with("/ws/2")),
                "no picture is downloaded: {asked:?}"
            );
            assert!(
                !asked.iter().any(|(_, path)| path == "/ws/2/recording"),
                "the recording is not searched once a cover is found: {asked:?}"
            );
        }

        #[tokio::test]
        async fn without_an_album_title_the_recording_leads_to_the_cover() {
            let server = server_with(groups(0, "Northern Lights"), recordings(&[7, 8]), &[8]).await;
            let query = CoverQuery {
                album: None,
                ..QUERY
            };
            let found = client(&server).try_cover_url(&query).await.unwrap();
            assert_eq!(
                found,
                Some(CoverAddress {
                    url: url(&server, 8),
                    found_by: FoundBy::Recording
                })
            );
            assert!(
                !requests(&server)
                    .await
                    .iter()
                    .any(|(_, path)| path == "/ws/2/release-group"),
                "no album search without an album title"
            );
        }

        #[tokio::test]
        async fn when_the_album_has_no_cover_the_recording_is_tried() {
            let server = server_with(groups(1, "Northern Lights"), recordings(&[1, 9]), &[9]).await;
            let found = client(&server).try_cover_url(&QUERY).await.unwrap();
            assert_eq!(found.map(|found| found.found_by), Some(FoundBy::Recording));
            // The release group already tried for the album is not asked again.
            let heads = requests(&server)
                .await
                .iter()
                .filter(|(verb, path)| verb == "HEAD" && path.contains(&group_id(1)))
                .count();
            assert_eq!(heads, 1);
        }

        #[tokio::test]
        async fn nothing_found_gives_none_and_the_tries_are_capped() {
            let server = server_with(groups(8, "Northern Lights"), recordings(&[]), &[]).await;
            assert_eq!(client(&server).try_cover_url(&QUERY).await.unwrap(), None);
            let heads = requests(&server)
                .await
                .iter()
                .filter(|(verb, _)| verb == "HEAD")
                .count();
            assert_eq!(heads, MAX_COVER_TRIES);
        }

        #[tokio::test]
        async fn the_archive_redirect_is_believed_without_being_followed() {
            let storage = MockServer::start().await;
            Mock::given(method("HEAD"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&storage)
                .await;
            let server = server_with(groups(1, "Northern Lights"), recordings(&[]), &[]).await;
            Mock::given(method("HEAD"))
                .and(path(format!(
                    "/caa/release-group/{}/front-500",
                    group_id(1)
                )))
                .respond_with(
                    ResponseTemplate::new(307)
                        .insert_header("location", format!("{}/1/image.jpg", storage.uri())),
                )
                .with_priority(1)
                .mount(&server)
                .await;
            let found = client(&server).try_cover_url(&QUERY).await.unwrap();
            assert_eq!(
                found,
                Some(CoverAddress {
                    url: url(&server, 1),
                    found_by: FoundBy::Album
                })
            );
            assert!(
                storage.received_requests().await.unwrap().is_empty(),
                "the storage is not asked"
            );
        }

        #[tokio::test]
        async fn a_cover_check_answered_404_is_none_and_500_is_unavailable() {
            for (status, expected) in [(404, Ok(None)), (500, Err(Unavailable))] {
                let server = MockServer::start().await;
                Mock::given(method("GET"))
                    .and(path("/ws/2/release-group"))
                    .respond_with(
                        ResponseTemplate::new(200).set_body_json(groups(1, "Northern Lights")),
                    )
                    .mount(&server)
                    .await;
                Mock::given(method("GET"))
                    .and(path("/ws/2/recording"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(recordings(&[])))
                    .mount(&server)
                    .await;
                Mock::given(method("HEAD"))
                    .respond_with(ResponseTemplate::new(status))
                    .mount(&server)
                    .await;
                assert_eq!(
                    client(&server).try_cover_url(&QUERY).await,
                    expected,
                    "{status}"
                );
            }
        }

        #[tokio::test]
        async fn a_server_error_is_not_taken_for_no_cover() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(500))
                .mount(&server)
                .await;
            assert_eq!(
                client(&server).try_cover_url(&QUERY).await,
                Err(Unavailable)
            );
        }
    }
}
