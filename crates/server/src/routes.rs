//! HTTP routes.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;

use actix_files::NamedFile;
use actix_web::http::header::{CacheControl, CacheDirective};
use actix_web::mime::{self, Mime};
use actix_web::{HttpRequest, HttpResponse, get, web};
use serde::ser::{SerializeStruct, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::Config;
use crate::covers::{self, CoverImage};
use crate::error::AppError;
use crate::grouping::{self, Library};
use crate::library::{self, Expect, TAG_CACHE_CAPACITY, TagCache};
use crate::models::{Album, Artist, Skipped, Track};
use crate::online::{OnlineClient, Unavailable};
use crate::text;

/// Version reported by `/` and `/health`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Longest accepted search text, in characters.
pub const MAX_QUERY_LEN: usize = 200;
/// The RustMusic icon, answered by `/favicon.ico` (the same file is embedded in the Windows
/// executable by `build.rs`).
pub const FAVICON: &[u8] = include_bytes!("../../../assets/icon.ico");

/// Error messages of the file routes.
pub mod messages {
    pub const NO_COVER: &str = "no cover image";
    pub const ONLINE_OFF: &str = "online extras are turned off";
    pub const ONLINE_UNAVAILABLE: &str = "online lookup unavailable";
    pub const NO_ARTIST: &str = "the file has no artist tag";
    pub const NO_MATCH: &str = "no matching recording found";
    pub const UNREADABLE: &str = "the file could not be read as audio";
}

/// State shared by every worker.
pub struct AppState {
    pub library_root: Option<PathBuf>,
    /// Information read from the audio files.
    pub tags: TagCache,
    /// The online extras, `None` when they are turned off.
    pub online: Option<OnlineClient>,
}

impl AppState {
    /// Builds the state from the configuration. Nothing is sent over the network here.
    pub fn new(config: &Config) -> Result<Self, reqwest::Error> {
        let online = if config.online {
            Some(OnlineClient::new(
                config.musicbrainz_url.clone(),
                config.coverart_url.clone(),
            )?)
        } else {
            None
        };
        Ok(Self {
            library_root: config.library_root.clone(),
            tags: TagCache::new(TAG_CACHE_CAPACITY),
            online,
        })
    }
}

/// Registers all routes.
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.service(home)
        .service(favicon)
        .service(health)
        .service(tracks)
        .service(albums)
        .service(artists)
        .service(search)
        .service(cover)
        .service(stream)
        .service(lookup);
}

#[derive(Debug, Deserialize)]
pub struct PathQuery {
    pub path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub path: Option<String>,
    pub query: Option<String>,
}

// Answers are structs rather than `json!` maps so that their fields keep a fixed order.

#[derive(Serialize)]
struct Welcome {
    message: String,
    version: &'static str,
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
    /// Whether the online extras are turned on.
    online: bool,
}

#[derive(Serialize)]
struct TracksAnswer<'a> {
    tracks: TracksJson<'a>,
    skipped: Vec<Skipped>,
}

#[derive(Serialize)]
struct AlbumsAnswer<'a> {
    albums: AlbumsJson<'a>,
    skipped: Vec<Skipped>,
}

#[derive(Serialize)]
struct ArtistsAnswer<'a> {
    artists: ArtistsJson<'a>,
    skipped: Vec<Skipped>,
}

#[derive(Serialize)]
struct SearchAnswer<'a> {
    tracks: TracksJson<'a>,
    albums: AlbumsJson<'a>,
    artists: ArtistsJson<'a>,
}

// Tracks and albums are shared in the library and carry no addresses, so the answers wrap them
// and write each address as they go instead of copying the library.

/// The relative address of a route for a file, such as `/stream?path=...`.
fn file_url(route: &str, path: &str) -> String {
    format!("/{route}?path={}", text::encode_query_value(path))
}

/// A track as answered: its fields, then the addresses of `/stream`, `/cover` and `/lookup`.
struct TrackJson<'a>(&'a Track);

impl Serialize for TrackJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let track = self.0;
        let mut out = serializer.serialize_struct("Track", 19)?;
        out.serialize_field("id", &track.id)?;
        out.serialize_field("path", &track.path)?;
        out.serialize_field("title", &track.title)?;
        out.serialize_field("artist", &track.artist)?;
        out.serialize_field("album", &track.album)?;
        out.serialize_field("album_artist", &track.album_artist)?;
        out.serialize_field("track_number", &track.track_number)?;
        out.serialize_field("disc_number", &track.disc_number)?;
        out.serialize_field("year", &track.year)?;
        out.serialize_field("genre", &track.genre)?;
        out.serialize_field("duration_ms", &track.duration_ms)?;
        out.serialize_field("bitrate_kbps", &track.bitrate_kbps)?;
        out.serialize_field("sample_rate_hz", &track.sample_rate_hz)?;
        out.serialize_field("channels", &track.channels)?;
        out.serialize_field("format", &track.format)?;
        out.serialize_field("size_bytes", &track.size_bytes)?;
        out.serialize_field("stream_url", &file_url("stream", &track.path))?;
        out.serialize_field("cover_url", &file_url("cover", &track.path))?;
        out.serialize_field("lookup_url", &file_url("lookup", &track.path))?;
        out.end()
    }
}

/// A list of tracks as answered.
struct TracksJson<'a>(&'a [Arc<Track>]);

impl Serialize for TracksJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|track| TrackJson(track)))
    }
}

/// An album as answered; its cover address is that of its first track.
struct AlbumJson<'a>(&'a Album);

impl Serialize for AlbumJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let album = self.0;
        let cover_url = album
            .tracks
            .first()
            .map(|track| file_url("cover", &track.path))
            .unwrap_or_default();
        let mut out = serializer.serialize_struct("Album", 8)?;
        out.serialize_field("id", &album.id)?;
        out.serialize_field("name", &album.name)?;
        out.serialize_field("artist", &album.artist)?;
        out.serialize_field("year", &album.year)?;
        out.serialize_field("track_count", &album.track_count)?;
        out.serialize_field("duration_ms", &album.duration_ms)?;
        out.serialize_field("cover_url", &cover_url)?;
        out.serialize_field("tracks", &TracksJson(&album.tracks))?;
        out.end()
    }
}

/// A list of albums as answered.
struct AlbumsJson<'a>(&'a [Arc<Album>]);

impl Serialize for AlbumsJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|album| AlbumJson(album)))
    }
}

/// An artist as answered.
struct ArtistJson<'a>(&'a Artist);

impl Serialize for ArtistJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let artist = self.0;
        let mut out = serializer.serialize_struct("Artist", 6)?;
        out.serialize_field("id", &artist.id)?;
        out.serialize_field("name", &artist.name)?;
        out.serialize_field("track_count", &artist.track_count)?;
        out.serialize_field("album_count", &artist.album_count)?;
        out.serialize_field("albums", &AlbumsJson(&artist.albums))?;
        out.serialize_field("loose_tracks", &TracksJson(&artist.loose_tracks))?;
        out.end()
    }
}

/// A list of artists as answered.
struct ArtistsJson<'a>(&'a [Arc<Artist>]);

impl Serialize for ArtistsJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|artist| ArtistJson(artist)))
    }
}

#[get("/")]
async fn home() -> HttpResponse {
    HttpResponse::Ok().json(Welcome {
        message: format!("Welcome to RustMusic {VERSION}"),
        version: VERSION,
    })
}

#[get("/favicon.ico")]
async fn favicon() -> HttpResponse {
    HttpResponse::Ok()
        .content_type("image/x-icon")
        .insert_header(CacheControl(vec![
            CacheDirective::Public,
            CacheDirective::MaxAge(86_400),
        ]))
        .body(FAVICON)
}

#[get("/health")]
async fn health(state: web::Data<AppState>) -> HttpResponse {
    HttpResponse::Ok().json(Health {
        status: "ok",
        version: VERSION,
        online: state.online.is_some(),
    })
}

#[get("/tracks")]
async fn tracks(
    state: web::Data<AppState>,
    query: web::Query<PathQuery>,
) -> Result<HttpResponse, AppError> {
    let (library, skipped) = load_library(&state, query.into_inner().path).await?;
    Ok(HttpResponse::Ok().json(TracksAnswer {
        tracks: TracksJson(&library.tracks),
        skipped,
    }))
}

#[get("/albums")]
async fn albums(
    state: web::Data<AppState>,
    query: web::Query<PathQuery>,
) -> Result<HttpResponse, AppError> {
    let (library, skipped) = load_library(&state, query.into_inner().path).await?;
    Ok(HttpResponse::Ok().json(AlbumsAnswer {
        albums: AlbumsJson(&library.albums),
        skipped,
    }))
}

#[get("/artists")]
async fn artists(
    state: web::Data<AppState>,
    query: web::Query<PathQuery>,
) -> Result<HttpResponse, AppError> {
    let (library, skipped) = load_library(&state, query.into_inner().path).await?;
    Ok(HttpResponse::Ok().json(ArtistsAnswer {
        artists: ArtistsJson(&library.artists),
        skipped,
    }))
}

#[get("/search")]
async fn search(
    state: web::Data<AppState>,
    query: web::Query<SearchQuery>,
) -> Result<HttpResponse, AppError> {
    let query = query.into_inner();
    let text = validate_search_query(query.query.as_deref())?;
    let (library, _) = load_library(&state, query.path).await?;
    let found = library.search(&text);
    Ok(HttpResponse::Ok().json(SearchAnswer {
        tracks: TracksJson(&found.tracks),
        albums: AlbumsJson(&found.albums),
        artists: ArtistsJson(&found.artists),
    }))
}

/// Where the cover of a file comes from.
enum LocalCover {
    Embedded(CoverImage),
    File(Box<NamedFile>, &'static str),
    /// No local cover; the artist (album artist preferred) and album tags, if any.
    Missing(Option<(String, String)>),
}

#[get("/cover")]
async fn cover(
    req: HttpRequest,
    state: web::Data<AppState>,
    query: web::Query<PathQuery>,
) -> Result<HttpResponse, AppError> {
    let raw = query.into_inner().path.unwrap_or_default();
    let shared = state.clone();
    let local = blocking(move || {
        let file = library::resolve(&raw, shared.library_root.as_deref(), Expect::AudioFile)?;
        if let Some(image) = covers::embedded_cover(&file) {
            return Ok(LocalCover::Embedded(image));
        }
        if let Some(image_path) = covers::folder_cover(&file) {
            match NamedFile::open(&image_path) {
                Ok(named) => {
                    return Ok(LocalCover::File(
                        Box::new(named),
                        covers::image_content_type(&image_path),
                    ));
                }
                Err(error) => log::warn!("cannot open {}: {error}", image_path.display()),
            }
        }
        let tags = match shared.tags.read_path(&file) {
            Ok((_, Ok(info))) => info
                .album_artist
                .clone()
                .or_else(|| info.artist.clone())
                .zip(info.album.clone()),
            _ => None,
        };
        Ok(LocalCover::Missing(tags))
    })
    .await?;

    let missing = match local {
        LocalCover::Embedded(image) => return Ok(image_response(&image.content_type, image.bytes)),
        LocalCover::File(named, content_type) => {
            return Ok(file_response(*named, content_type, &req));
        }
        LocalCover::Missing(tags) => tags,
    };
    if let (Some(online), Some((artist, album))) = (state.online.as_ref(), missing)
        && let Some(image) = online.cover(&artist, &album).await
    {
        return Ok(image_response(&image.content_type, image.bytes.clone()));
    }
    Err(AppError::not_found(messages::NO_COVER))
}

#[get("/stream")]
async fn stream(
    req: HttpRequest,
    state: web::Data<AppState>,
    query: web::Query<PathQuery>,
) -> Result<HttpResponse, AppError> {
    let raw = query.into_inner().path.unwrap_or_default();
    let shared = state.clone();
    let (named, content_type) = blocking(move || {
        let file = library::resolve(&raw, shared.library_root.as_deref(), Expect::AudioFile)?;
        let content_type = library::audio_content_type(&file).unwrap_or("application/octet-stream");
        let named = NamedFile::open(&file).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                AppError::not_found("file not found")
            } else {
                log::error!("cannot open {}: {error}", file.display());
                AppError::Internal
            }
        })?;
        Ok((named, content_type))
    })
    .await?;
    Ok(file_response(named, content_type, &req))
}

#[get("/lookup")]
async fn lookup(
    state: web::Data<AppState>,
    query: web::Query<PathQuery>,
) -> Result<HttpResponse, AppError> {
    let Some(online) = state.online.as_ref() else {
        return Err(AppError::forbidden(messages::ONLINE_OFF));
    };
    let raw = query.into_inner().path.unwrap_or_default();
    let shared = state.clone();
    let track: Track = blocking(move || {
        let file = library::resolve(&raw, shared.library_root.as_deref(), Expect::AudioFile)?;
        match shared.tags.read_path(&file) {
            Ok((size, Ok(info))) => Ok(library::track_from(&file, size, &info)),
            Ok((_, Err(_))) => Err(AppError::bad_request(messages::UNREADABLE)),
            Err(error) => {
                log::error!("cannot read {}: {error}", file.display());
                Err(AppError::Internal)
            }
        }
    })
    .await?;

    let Some(artist) = track.artist.as_deref() else {
        return Err(AppError::not_found(messages::NO_ARTIST));
    };
    match online
        .lookup(artist, &track.title, track.album.as_deref())
        .await
    {
        Ok(Some(details)) => Ok(HttpResponse::Ok().json(details)),
        Ok(None) => Err(AppError::not_found(messages::NO_MATCH)),
        Err(Unavailable) => Err(AppError::upstream(messages::ONLINE_UNAVAILABLE)),
    }
}

/// Answer for unknown routes.
pub async fn not_found(req: HttpRequest) -> HttpResponse {
    log::debug!("no route for {} {}", req.method(), req.path());
    HttpResponse::NotFound().json(json!({ "message": "route not found" }))
}

/// JSON 400 answer for query strings that cannot be decoded.
pub fn query_config() -> web::QueryConfig {
    web::QueryConfig::default().error_handler(|error, _req| {
        log::debug!("invalid query string: {error}");
        AppError::bad_request("invalid query parameters").into()
    })
}

/// Validates the `query` parameter of `/search`: spaces are collapsed, and the text must not
/// be empty or longer than [`MAX_QUERY_LEN`] characters.
pub fn validate_search_query(query: Option<&str>) -> Result<String, AppError> {
    let text = text::normalize(query.unwrap_or_default());
    if text.is_empty() {
        return Err(AppError::bad_request("missing parameter: query"));
    }
    if text.chars().count() > MAX_QUERY_LEN {
        return Err(AppError::bad_request(format!(
            "parameter query is longer than {MAX_QUERY_LEN} characters"
        )));
    }
    Ok(text)
}

/// Runs blocking filesystem work off the async threads.
async fn blocking<T, F>(work: F) -> Result<T, AppError>
where
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
    T: Send + 'static,
{
    web::block(work).await.map_err(|error| {
        log::error!("blocking task failed: {error}");
        AppError::Internal
    })?
}

/// Scans the requested folder (through the tag cache) and groups the tracks.
async fn load_library(
    state: &web::Data<AppState>,
    path: Option<String>,
) -> Result<(Library, Vec<Skipped>), AppError> {
    let raw = path.unwrap_or_default();
    let shared = state.clone();
    let (library, skipped) = blocking(move || {
        let folder = library::resolve(&raw, shared.library_root.as_deref(), Expect::Folder)?;
        let files = library::scan(&folder, &shared.tags)?;
        // Not `tracks`: that name is the route's service in this module.
        let (scanned, skipped) = library::tracks_and_skipped(&files);
        Ok((grouping::build(scanned), skipped))
    })
    .await?;
    log::info!(
        "scan finished: {} tracks, {} skipped",
        library.tracks.len(),
        skipped.len()
    );
    Ok((library, skipped))
}

fn parse_mime(content_type: &str) -> Mime {
    content_type
        .parse()
        .unwrap_or(mime::APPLICATION_OCTET_STREAM)
}

/// An image held in memory.
fn image_response(content_type: &str, bytes: Vec<u8>) -> HttpResponse {
    HttpResponse::Ok()
        .content_type(parse_mime(content_type))
        .body(bytes)
}

/// A file from disk, with `Range` support (206 partial content) from `actix-files`.
fn file_response(named: NamedFile, content_type: &str, req: &HttpRequest) -> HttpResponse {
    named
        .set_content_type(parse_mime(content_type))
        .disable_content_disposition()
        .into_response(req)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_query_is_required_and_normalised() {
        assert_eq!(
            validate_search_query(Some("  daft   punk ")).unwrap(),
            "daft punk"
        );
        for bad in [None, Some(""), Some("   ")] {
            assert_eq!(
                validate_search_query(bad),
                Err(AppError::bad_request("missing parameter: query"))
            );
        }
        let long = "a".repeat(MAX_QUERY_LEN + 1);
        assert_eq!(
            validate_search_query(Some(long.as_str())),
            Err(AppError::bad_request(
                "parameter query is longer than 200 characters"
            ))
        );
        let longest = "é".repeat(MAX_QUERY_LEN);
        assert!(validate_search_query(Some(longest.as_str())).is_ok());
    }

    #[test]
    fn content_types_fall_back_to_octet_stream() {
        assert_eq!(parse_mime("audio/flac").essence_str(), "audio/flac");
        assert_eq!(parse_mime("image/webp").essence_str(), "image/webp");
        assert_eq!(parse_mime("not a type"), mime::APPLICATION_OCTET_STREAM);
    }
}
