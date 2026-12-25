//! Resolving the requested paths, walking folders and reading audio tags.
//!
//! Everything here is blocking filesystem work; callers run it on a blocking thread.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::SystemTime;

use lofty::config::ParseOptions;
use lofty::prelude::{Accessor, AudioFile, ItemKey, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::Tag;
use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::models::{Skipped, Track};
use crate::text::{Id, Texts, truncate};

/// File extensions (lower case) of the supported audio formats, with the content type used to
/// stream them. Each one is a format the `lofty` crate reads: MPEG audio, FLAC, WAV, AIFF,
/// MP4/M4A, AAC (ADTS), Ogg Vorbis, Opus, Speex, Monkey's Audio, WavPack and Musepack.
pub const SUPPORTED_FORMATS: &[(&str, &str)] = &[
    ("aac", "audio/aac"),
    ("aif", "audio/aiff"),
    ("aiff", "audio/aiff"),
    ("ape", "audio/x-ape"),
    ("flac", "audio/flac"),
    ("m4a", "audio/mp4"),
    ("mp3", "audio/mpeg"),
    ("mpc", "audio/x-musepack"),
    ("ogg", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("spx", "audio/ogg"),
    ("wav", "audio/wav"),
    ("wv", "audio/x-wavpack"),
];

/// Number of files whose tags are kept in memory by default.
pub const TAG_CACHE_CAPACITY: usize = 100_000;
/// Longest error text kept in a `skipped` reason.
const MAX_REASON_LEN: usize = 200;

/// The lower-case extension of `path`, if it has one.
pub fn extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
}

/// The content type used to stream an audio file, or `None` when the format is not supported.
pub fn audio_content_type(path: &Path) -> Option<&'static str> {
    let ext = extension(path)?;
    SUPPORTED_FORMATS
        .iter()
        .find(|(supported, _)| *supported == ext)
        .map(|(_, content_type)| *content_type)
}

/// Whether the file's extension is a supported audio format (case-insensitive).
pub fn is_supported_audio(path: &Path) -> bool {
    audio_content_type(path).is_some()
}

/// The path as a string for JSON output.
pub fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Resolves a path without touching the filesystem: removes `.` and applies `..`.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match result.components().next_back() {
                Some(Component::Normal(_)) => {
                    result.pop();
                }
                // `..` at the root stays at the root.
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => result.push(component),
            },
            other => result.push(other),
        }
    }
    result
}

/// Whether `path` is `root` or lies inside it. Both must be in the same form (canonical or
/// lexically normalised absolute paths).
pub fn is_inside(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

/// What the `path` parameter must name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// A folder to scan.
    Folder,
    /// A file with a supported audio extension.
    AudioFile,
}

/// Turns the `path` query parameter into a canonical folder or audio file.
///
/// Canonicalisation uses [`dunce::canonicalize`]: on Windows it gives the usual `C:\Music` form
/// instead of the verbatim `\\?\C:\Music` form, like the library root from the configuration.
///
/// A relative path is taken relative to the library root when one is set. With a library root,
/// a path outside it is refused (403) even when it does not exist, so the answer does not reveal
/// which paths exist elsewhere.
pub fn resolve(
    raw: &str,
    library_root: Option<&Path>,
    expect: Expect,
) -> Result<PathBuf, AppError> {
    if raw.trim().is_empty() {
        return Err(AppError::bad_request("missing parameter: path"));
    }
    if raw.contains('\0') {
        return Err(AppError::bad_request("invalid parameter: path"));
    }
    let requested = Path::new(raw);
    let candidate = match library_root {
        Some(root) if requested.is_relative() => root.join(requested),
        _ => requested.to_path_buf(),
    };
    let outside = AppError::forbidden("path is outside the library root");

    match dunce::canonicalize(&candidate) {
        Ok(canonical) => {
            if library_root.is_some_and(|root| !is_inside(&canonical, root)) {
                return Err(outside);
            }
            match expect {
                Expect::Folder if canonical.is_dir() => Ok(canonical),
                Expect::Folder => Err(AppError::bad_request("path is not a folder")),
                Expect::AudioFile if !canonical.is_file() => {
                    Err(AppError::bad_request("path is not a file"))
                }
                Expect::AudioFile if !is_supported_audio(&canonical) => {
                    Err(AppError::bad_request("path is not a supported audio file"))
                }
                Expect::AudioFile => Ok(canonical),
            }
        }
        Err(error) => {
            if let Some(root) = library_root
                && !is_inside(&lexical_normalize(&candidate), root)
            {
                return Err(outside);
            }
            if error.kind() == ErrorKind::NotFound {
                Err(AppError::not_found(match expect {
                    Expect::Folder => "folder not found",
                    Expect::AudioFile => "file not found",
                }))
            } else {
                log::error!("cannot resolve {}: {error}", candidate.display());
                Err(AppError::Internal)
            }
        }
    }
}

/// Tags and audio properties read from one file. Missing values are `None`.
///
/// It can be saved and read back with serde (the player keeps a library cache file).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FileInfo {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub duration_ms: Option<u64>,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u8>,
}

/// The information read from a file, or why it could not be read.
pub type ReadResult = Result<Arc<FileInfo>, String>;

fn non_empty(value: Option<impl AsRef<str>>) -> Option<String> {
    value
        .map(|text| text.as_ref().trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn leading_year(text: &str) -> Option<u32> {
    let digits: String = text.trim().chars().take(4).collect();
    if digits.len() == 4 && digits.chars().all(|c| c.is_ascii_digit()) {
        digits.parse().ok().filter(|year| *year > 0)
    } else {
        None
    }
}

fn year_of(tag: &Tag) -> Option<u32> {
    if let Some(date) = tag.date()
        && date.year > 0
    {
        return Some(u32::from(date.year));
    }
    [
        ItemKey::Year,
        ItemKey::RecordingDate,
        ItemKey::ReleaseDate,
        ItemKey::OriginalReleaseDate,
    ]
    .into_iter()
    .filter_map(|key| tag.get_string(key))
    .find_map(leading_year)
}

/// Reads the tags and audio properties of one file. Fails when the file cannot be parsed as
/// audio; a file without tags gives empty tags.
pub fn read_info(path: &Path) -> Result<FileInfo, String> {
    // Reading the audio properties also makes the parser reject files that only carry an
    // audio extension. Pictures are only read by `GET /cover`.
    let options = ParseOptions::new().read_cover_art(false);
    let tagged = Probe::open(path)
        .and_then(|probe| probe.options(options).read())
        .map_err(|error| error.to_string())?;

    let properties = tagged.properties();
    let mut info = FileInfo {
        duration_ms: u64::try_from(properties.duration().as_millis())
            .ok()
            .filter(|ms| *ms > 0),
        bitrate_kbps: properties
            .audio_bitrate()
            .or_else(|| properties.overall_bitrate())
            .filter(|kbps| *kbps > 0),
        sample_rate_hz: properties.sample_rate().filter(|hz| *hz > 0),
        channels: properties.channels().filter(|count| *count > 0),
        ..FileInfo::default()
    };

    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        info.title = non_empty(tag.title());
        info.artist = non_empty(tag.artist());
        info.album = non_empty(tag.album());
        info.album_artist = non_empty(tag.get_string(ItemKey::AlbumArtist));
        info.track_number = tag.track().filter(|number| *number > 0);
        info.disc_number = tag.disk().filter(|number| *number > 0);
        info.year = year_of(tag);
        info.genre = non_empty(tag.genre());
    }
    Ok(info)
}

/// In-memory cache of the information read from each file, valid while the file's size and
/// modification time are unchanged. When it is full, the least recently used tenth is dropped.
pub struct TagCache {
    entries: Mutex<HashMap<PathBuf, CachedInfo>>,
    capacity: usize,
    parses: AtomicU64,
    clock: AtomicU64,
}

struct CachedInfo {
    size: u64,
    modified: SystemTime,
    last_used: u64,
    info: ReadResult,
}

impl TagCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            capacity: capacity.max(1),
            parses: AtomicU64::new(0),
            clock: AtomicU64::new(0),
        }
    }

    /// The information of the file at `path`, whose size and modification time are given;
    /// read from the file only when the cache has nothing valid for it.
    pub fn read(&self, path: &Path, size: u64, modified: Option<SystemTime>) -> ReadResult {
        let now = self.clock.fetch_add(1, Ordering::Relaxed);
        if let Some(modified) = modified {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = entries.get_mut(path)
                && entry.size == size
                && entry.modified == modified
            {
                entry.last_used = now;
                return entry.info.clone();
            }
        }

        self.parses.fetch_add(1, Ordering::Relaxed);
        let info = read_info(path).map(Arc::new).map_err(|error| {
            log::debug!("cannot read {}: {error}", path.display());
            error
        });

        // Without a modification time a change could go unnoticed, so nothing is cached.
        if let Some(modified) = modified {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            if !entries.contains_key(path) && entries.len() >= self.capacity {
                self.evict(&mut entries);
            }
            entries.insert(
                path.to_path_buf(),
                CachedInfo {
                    size,
                    modified,
                    last_used: now,
                    info: info.clone(),
                },
            );
        }
        info
    }

    /// What is known of each file, in the same order; `None` for one that has to be read.
    fn known(&self, files: &[FoundFile]) -> Vec<Option<ReadResult>> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        files
            .iter()
            .map(|file| {
                let entry = entries.get_mut(&file.path)?;
                if entry.size != file.size || Some(entry.modified) != file.modified {
                    return None;
                }
                entry.last_used = self.clock.fetch_add(1, Ordering::Relaxed);
                Some(entry.info.clone())
            })
            .collect()
    }

    /// Reads the size and modification time of `path`, then its information.
    pub fn read_path(&self, path: &Path) -> io::Result<(u64, ReadResult)> {
        let metadata = fs::metadata(path)?;
        let size = metadata.len();
        Ok((size, self.read(path, size, metadata.modified().ok())))
    }

    /// Drops the least recently used tenth of the entries.
    fn evict(&self, entries: &mut HashMap<PathBuf, CachedInfo>) {
        let mut used: Vec<u64> = entries.values().map(|entry| entry.last_used).collect();
        used.sort_unstable();
        let count = (self.capacity / 10).max(1);
        if let Some(&cutoff) = used.get(count.saturating_sub(1)) {
            entries.retain(|_, entry| entry.last_used > cutoff);
        }
    }

    /// Every cached entry, in no particular order, so that a program can save the cache.
    pub fn entries(&self) -> Vec<CacheEntry> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries
            .iter()
            .map(|(path, entry)| CacheEntry {
                path: path.clone(),
                size: entry.size,
                modified: entry.modified,
                info: entry.info.clone(),
            })
            .collect()
    }

    /// Adds saved entries. They are used like entries read in this run: only while the file's
    /// size and modification time are unchanged. Entries beyond the capacity are ignored.
    pub fn insert_entries(&self, saved: impl IntoIterator<Item = CacheEntry>) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        for entry in saved {
            if !entries.contains_key(&entry.path) && entries.len() >= self.capacity {
                break;
            }
            let now = self.clock.fetch_add(1, Ordering::Relaxed);
            entries.insert(
                entry.path,
                CachedInfo {
                    size: entry.size,
                    modified: entry.modified,
                    last_used: now,
                    info: entry.info,
                },
            );
        }
    }

    /// Forgets every entry and gives their memory back.
    pub fn clear(&self) {
        *self.entries.lock().unwrap_or_else(PoisonError::into_inner) = HashMap::new();
    }

    /// Number of times a file was actually parsed (for diagnostics and tests).
    pub fn parse_count(&self) -> u64 {
        self.parses.load(Ordering::Relaxed)
    }

    /// Number of cached files.
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One entry of a [`TagCache`]: the information read from a file of the given size and
/// modification time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
    pub info: ReadResult,
}

/// A supported audio file found by a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    pub path: PathBuf,
    pub size: u64,
    /// When the file was last modified, when the system says.
    pub modified: Option<SystemTime>,
    pub info: ReadResult,
}

/// Walks `root` recursively and returns the supported audio files with their information,
/// ordered by path. Other files are ignored. Symbolic links are not followed, so the scan cannot
/// leave the folder or loop. Unreadable sub-folders are skipped with a warning; an unreadable
/// `root` is an error.
pub fn scan(root: &Path, cache: &TagCache) -> Result<Vec<ScannedFile>, AppError> {
    scan_with_progress(root, cache, |_, _| ControlFlow::Continue(()))
}

/// Like [`scan`], and calls `progress(done, total)` once the folder has been walked (with
/// `done` 0) and after each file has been read. When `progress` answers
/// [`ControlFlow::Break`], the scan stops and returns the files read so far.
pub fn scan_with_progress<F>(
    root: &Path,
    cache: &TagCache,
    mut progress: F,
) -> Result<Vec<ScannedFile>, AppError>
where
    F: FnMut(usize, usize) -> ControlFlow<()>,
{
    let found = find_files(root)?;
    Ok(read_files(found, cache, |step| {
        progress(step.done, step.total)
    }))
}

/// How far [`read_files`] is.
pub struct Step<'a> {
    pub done: usize,
    pub total: usize,
    /// Whether this step read the last of the first and last files of the folders: the moment
    /// when [`Self::preview`] says most for the least reading. Files are read at once, so a few
    /// others may have been read by then.
    pub folders_known: bool,
    /// A place for every file, in path order, filled once the file has been read.
    files: &'a [Option<ScannedFile>],
    /// The files that were not known, with their places; those read are here too.
    unknown: &'a [(usize, FoundFile)],
}

impl Step<'_> {
    /// The files read so far, in path order.
    pub fn files(&self) -> impl Iterator<Item = &ScannedFile> {
        self.files.iter().flatten()
    }

    /// Every file, in no particular order: what was read, and a guess for each file still to
    /// be read. The guess is the name of the file, with the album and the artist of its folder
    /// when all that was read of the folder has the same ones.
    pub fn preview(&self) -> Vec<ScannedFile> {
        let mut folders: HashMap<&Path, FileInfo> = HashMap::new();
        for file in self.files() {
            let (Some(folder), Ok(info)) = (file.path.parent(), &file.info) else {
                continue;
            };
            folders
                .entry(folder)
                .and_modify(|known| keep_common(known, info))
                .or_insert_with(|| FileInfo::clone(info));
        }
        let guesses = self
            .unknown
            .iter()
            .filter(|(index, _)| self.files.get(*index).is_some_and(Option::is_none))
            .map(|(_, file)| {
                let known = file.path.parent().and_then(|folder| folders.get(folder));
                ScannedFile {
                    path: file.path.clone(),
                    size: file.size,
                    modified: file.modified,
                    info: Ok(Arc::new(guess(&file.path, known))),
                }
            });
        self.files().cloned().chain(guesses).collect()
    }
}

/// Forgets what is not the same in both, as far as [`guess`] uses it.
fn keep_common(known: &mut FileInfo, other: &FileInfo) {
    fn keep<T: PartialEq>(known: &mut Option<T>, other: &Option<T>) {
        if known != other {
            *known = None;
        }
    }
    keep(&mut known.album, &other.album);
    keep(&mut known.album_artist, &other.album_artist);
    keep(&mut known.artist, &other.artist);
    keep(&mut known.year, &other.year);
    keep(&mut known.genre, &other.genre);
}

/// What a file that was not read yet probably holds, from its name and its folder.
fn guess(path: &Path, folder: Option<&FileInfo>) -> FileInfo {
    let stem = file_stem(path);
    let (track_number, title) = numbered_title(&stem);
    let mut info = FileInfo {
        title: Some(title.to_owned()),
        track_number,
        ..FileInfo::default()
    };
    // Without one album for the folder, its files have nothing to do with each other.
    if let Some(folder) = folder.filter(|folder| folder.album.is_some()) {
        info.album.clone_from(&folder.album);
        info.album_artist.clone_from(&folder.album_artist);
        info.artist.clone_from(&folder.artist);
        info.year = folder.year;
        info.genre.clone_from(&folder.genre);
    }
    info
}

/// The track number and the title in a file name such as `03 - Digital Love`.
fn numbered_title(stem: &str) -> (Option<u32>, &str) {
    let title = stem.trim_start_matches(|c: char| c.is_ascii_digit());
    let digits = stem.len() - title.len();
    let rest = title.trim_start_matches([' ', '-', '.', '_', ')']);
    let number = stem
        .get(..digits)
        .filter(|digits| (2..=3).contains(&digits.len()))
        .and_then(|digits| digits.parse().ok())
        .filter(|number| *number > 0);
    match number {
        Some(number) if rest.is_empty() => (Some(number), stem),
        Some(number) if rest.len() < title.len() => (Some(number), rest),
        _ => (None, stem),
    }
}

/// Puts the first and the last file of each folder first, and says which places those have. The
/// files are in path order.
fn edges_first(files: &mut [(usize, FoundFile)]) -> HashSet<usize> {
    let mut last: HashMap<PathBuf, usize> = HashMap::new();
    let mut edges = HashSet::new();
    for (index, file) in files.iter() {
        let folder = file.path.parent().unwrap_or(&file.path);
        if let Some(place) = last.get_mut(folder) {
            *place = *index;
        } else {
            edges.insert(*index);
            last.insert(folder.to_path_buf(), *index);
        }
    }
    edges.extend(last.into_values());
    files.sort_by_key(|(index, _)| !edges.contains(index));
    edges
}

/// The information of the files found by [`find_files`], from the cache or read from the file,
/// with progress as in [`scan_with_progress`].
///
/// Several files are read at once: opening one takes far longer than parsing it (the disk, the
/// network, the system's antivirus), most of all the first time.
pub fn read_files<F>(found: Vec<FoundFile>, cache: &TagCache, mut progress: F) -> Vec<ScannedFile>
where
    F: FnMut(Step<'_>) -> ControlFlow<()>,
{
    let total = found.len();
    let mut read: Vec<Option<ScannedFile>> = Vec::new();
    let mut done = 0;
    let mut step = |done: usize,
                    folders_known: bool,
                    files: &[Option<ScannedFile>],
                    unknown: &[(usize, FoundFile)]| {
        progress(Step {
            done,
            total,
            folders_known,
            files,
            unknown,
        })
        .is_break()
    };
    if step(done, false, &read, &[]) {
        return Vec::new();
    }

    // What the cache knows needs no reader: at most starts of the player, that is everything.
    let known = cache.known(&found);
    let mut unknown = Vec::new();
    read.reserve_exact(total);
    for (index, (file, info)) in found.into_iter().zip(known).enumerate() {
        read.push(match info {
            Some(info) => Some(ScannedFile {
                path: file.path,
                size: file.size,
                modified: file.modified,
                info,
            }),
            None => {
                unknown.push((index, file));
                None
            }
        });
    }
    let mut edges_left = edges_first(&mut unknown);
    for _ in unknown.len()..total {
        done += 1;
        if step(done, false, &read, &unknown) {
            return read.into_iter().flatten().take(done).collect();
        }
    }

    let readers = thread::available_parallelism()
        .map_or(1, usize::from)
        .saturating_mul(2)
        .min(MAX_READERS)
        .min(unknown.len());
    let next = AtomicUsize::new(0);
    let (sender, results) = mpsc::sync_channel(READ_AHEAD);
    thread::scope(|scope| {
        for _ in 0..readers {
            let (sender, next, unknown) = (sender.clone(), &next, &unknown);
            scope.spawn(move || {
                while let Some((index, file)) = unknown.get(next.fetch_add(1, Ordering::Relaxed)) {
                    // Nobody listens any more once the scan is stopped.
                    if sender.send((*index, scan_file(&file.path, cache))).is_err() {
                        return;
                    }
                }
            });
        }
        drop(sender);
        // Moved in, so that stopping early also stops the readers.
        for (index, file) in results {
            if let Some(slot) = read.get_mut(index) {
                *slot = file;
            }
            done += 1;
            // By place and not by count: any reader may be done before another.
            let folders_known = edges_left.remove(&index) && edges_left.is_empty();
            if step(done, folders_known, &read, &unknown) {
                break;
            }
        }
    });
    read.into_iter().flatten().collect()
}

/// Most files read at once by a scan. They mostly wait for the antivirus or the network, so
/// there may be more of them than processors.
const MAX_READERS: usize = 16;
/// Files read before the scan has taken note of them, at most.
const READ_AHEAD: usize = 1024;
/// Most folders listed at once.
const MAX_WALKERS: usize = 8;

/// The information of one file found by a walk; `None` when it is gone or cannot be opened.
fn scan_file(path: &Path, cache: &TagCache) -> Option<ScannedFile> {
    // The same call as for single files, so both see the same modification time.
    let metadata = fs::metadata(path)
        .inspect_err(|error| log::warn!("skipping {}: {error}", path.display()))
        .ok()?;
    let (size, modified) = (metadata.len(), metadata.modified().ok());
    Some(ScannedFile {
        path: path.to_path_buf(),
        size,
        modified,
        info: cache.read(path, size, modified),
    })
}

/// A supported audio file found by a walk, not read yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// The folders still to list, and how many are being listed.
struct Walk {
    pending: Vec<PathBuf>,
    busy: usize,
}

/// The supported audio files under `root`, ordered by path, with their size and modification
/// time as the folder lists them (on Windows this opens no file). Several folders are listed
/// at once.
pub fn find_files(root: &Path) -> Result<Vec<FoundFile>, AppError> {
    let mut files = Vec::new();
    let mut pending = Vec::new();
    list_folder(root, &mut files, &mut pending).map_err(|error| {
        log::error!("cannot read folder {}: {error}", root.display());
        AppError::Internal
    })?;

    let walkers = if pending.is_empty() {
        0
    } else {
        thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_WALKERS)
    };
    let walk = Mutex::new(Walk { pending, busy: 0 });
    let changed = Condvar::new();
    thread::scope(|scope| {
        let walkers: Vec<_> = (0..walkers)
            .map(|_| scope.spawn(|| walk_folders(&walk, &changed)))
            .collect();
        for walker in walkers {
            files.extend(walker.join().unwrap_or_default());
        }
    });
    files.sort_unstable_by(|a, b| {
        a.path
            .as_os_str()
            .as_encoded_bytes()
            .cmp(b.path.as_os_str().as_encoded_bytes())
    });
    Ok(files)
}

/// Lists folders until none is left, here or with the other walkers.
fn walk_folders(walk: &Mutex<Walk>, changed: &Condvar) -> Vec<FoundFile> {
    let mut files = Vec::new();
    let mut inner = Vec::new();
    let mut state = walk.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if let Some(folder) = state.pending.pop() {
            state.busy += 1;
            drop(state);
            if let Err(error) = list_folder(&folder, &mut files, &mut inner) {
                log::warn!("skipping folder {}: {error}", folder.display());
            }
            state = walk.lock().unwrap_or_else(PoisonError::into_inner);
            state.busy -= 1;
            state.pending.append(&mut inner);
            changed.notify_all();
        } else if state.busy == 0 {
            return files;
        } else {
            state = changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Adds the audio files of one folder to `files` and its folders to `folders`.
fn list_folder(
    dir: &Path,
    files: &mut Vec<FoundFile>,
    folders: &mut Vec<PathBuf>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                log::warn!("skipping an entry of {}: {error}", dir.display());
                continue;
            }
        };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            log::warn!("skipping {}: unknown file type", path.display());
            continue;
        };
        if file_type.is_dir() {
            folders.push(path);
        } else if file_type.is_file() && is_supported_audio(&path) {
            match entry.metadata() {
                Ok(metadata) => files.push(FoundFile {
                    path,
                    size: metadata.len(),
                    modified: metadata.modified().ok(),
                }),
                Err(error) => log::warn!("skipping {}: {error}", path.display()),
            }
        } else {
            log::debug!("ignoring {}", path.display());
        }
    }
    Ok(())
}

/// Builds the track answered for an audio file.
pub fn track_from(path: &Path, size: u64, info: &FileInfo) -> Track {
    shared_track(path, size, None, info, &mut Texts::default())
}

/// Builds a track that shares its names with the others made with `texts`.
fn shared_track(
    path: &Path,
    size: u64,
    modified: Option<SystemTime>,
    info: &FileInfo,
    texts: &mut Texts,
) -> Track {
    let display = display_path(path);
    let mut share = |text: &Option<String>| text.as_deref().map(|text| texts.share(text));
    Track {
        id: Id::of(&format!("track:{display}")),
        title: match &info.title {
            Some(title) => title.as_str().into(),
            None => file_stem(path).into(),
        },
        artist: share(&info.artist),
        album: share(&info.album),
        album_artist: share(&info.album_artist),
        track_number: info.track_number,
        disc_number: info.disc_number,
        year: info.year,
        genre: share(&info.genre),
        duration_ms: info.duration_ms,
        bitrate_kbps: info.bitrate_kbps,
        sample_rate_hz: info.sample_rate_hz,
        channels: info.channels,
        format: texts.share(&extension(path).unwrap_or_default()),
        size_bytes: size,
        modified,
        path: display.into(),
    }
}

/// The reason given for a file that could not be read.
pub fn skipped_reason(error: &str) -> String {
    truncate(
        &format!("the file could not be read as audio: {error}"),
        MAX_REASON_LEN,
    )
}

/// Splits scanned files into tracks and skipped files, both in path order.
pub fn tracks_and_skipped<'a>(
    files: impl IntoIterator<Item = &'a ScannedFile>,
) -> (Vec<Track>, Vec<Skipped>) {
    let mut texts = Texts::default();
    let mut tracks = Vec::new();
    let mut skipped = Vec::new();
    for file in files {
        match &file.info {
            Ok(info) => tracks.push(shared_track(
                &file.path,
                file.size,
                file.modified,
                info,
                &mut texts,
            )),
            Err(error) => skipped.push(Skipped {
                path: display_path(&file.path),
                reason: skipped_reason(error),
            }),
        }
    }
    (tracks, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lofty::config::WriteOptions;
    use lofty::tag::{TagExt, TagType};

    /// Writes a short silent PCM WAV file (8 kHz, mono, 16 bits, 100 ms).
    fn write_wav(path: &Path, title: Option<&str>) {
        let data_len: u32 = 1600;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&8000u32.to_le_bytes());
        bytes.extend_from_slice(&16000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.resize(bytes.len() + data_len as usize, 0);
        fs::write(path, bytes).unwrap();
        if let Some(title) = title {
            let mut tag = Tag::new(TagType::RiffInfo);
            tag.set_title(title.to_owned());
            tag.save_to_path(path, WriteOptions::default()).unwrap();
        }
    }

    #[test]
    fn scanned_files_carry_their_modification_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        write_wav(&path, Some("A"));
        let when = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(when)
            .unwrap();
        let files = scan(dir.path(), &TagCache::new(10)).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].modified, Some(when));
    }

    #[test]
    fn supported_extensions_are_known_to_lofty() {
        for (ext, content_type) in SUPPORTED_FORMATS {
            assert!(
                lofty::file::FileType::from_ext(ext).is_some(),
                "{ext} is not a lofty format"
            );
            assert_eq!(*ext, ext.to_lowercase());
            assert!(content_type.starts_with("audio/"), "{content_type}");
        }
    }

    #[test]
    fn audio_files_are_recognised_by_extension() {
        assert!(is_supported_audio(Path::new("/m/song.mp3")));
        assert!(is_supported_audio(Path::new("/m/song.FLAC")));
        assert!(is_supported_audio(Path::new("song.Opus")));
        assert!(!is_supported_audio(Path::new("/m/song.wma")));
        assert!(!is_supported_audio(Path::new("/m/cover.jpg")));
        assert!(!is_supported_audio(Path::new("/m/mp3")));
        assert_eq!(audio_content_type(Path::new("a.MP3")), Some("audio/mpeg"));
        assert_eq!(audio_content_type(Path::new("a.flac")), Some("audio/flac"));
    }

    #[test]
    fn years_are_read_from_the_start_of_dates() {
        assert_eq!(leading_year("2001"), Some(2001));
        assert_eq!(leading_year(" 1999-03-12 "), Some(1999));
        assert_eq!(leading_year("99"), None);
        assert_eq!(leading_year("0000"), None);
        assert_eq!(leading_year("circa 2001"), None);
    }

    #[test]
    fn tracks_fall_back_to_the_file_name() {
        let track = track_from(Path::new("/m/My Song.final.mp3"), 42, &FileInfo::default());
        assert_eq!(track.title, "My Song.final");
        assert_eq!(track.artist, None);
        assert_eq!(track.format, "mp3");
        assert_eq!(track.size_bytes, 42);
        assert_eq!(
            track.id,
            crate::text::stable_id("track:/m/My Song.final.mp3")
        );
    }

    #[test]
    fn lexical_normalize_applies_dot_dot() {
        assert_eq!(
            lexical_normalize(Path::new("/music/./a/../b")),
            PathBuf::from("/music/b")
        );
        assert_eq!(
            lexical_normalize(Path::new("/music/../../etc")),
            PathBuf::from("/etc")
        );
    }

    #[test]
    fn inside_check_compares_components() {
        assert!(is_inside(Path::new("/music"), Path::new("/music")));
        assert!(is_inside(Path::new("/music/a"), Path::new("/music")));
        assert!(!is_inside(Path::new("/musicx"), Path::new("/music")));
        assert!(!is_inside(Path::new("/etc"), Path::new("/music")));
    }

    #[test]
    fn resolve_checks_the_library_root_and_the_kind_of_path() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("library");
        let inside = root.join("album");
        let outside = base.path().join("other");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("file.mp3"), b"x").unwrap();
        fs::write(root.join("notes.txt"), b"x").unwrap();
        let root = dunce::canonicalize(&root).unwrap();
        let folder = |raw: &str| resolve(raw, Some(&root), Expect::Folder);
        let file = |raw: &str| resolve(raw, Some(&root), Expect::AudioFile);

        let resolved = folder(inside.to_str().unwrap()).unwrap();
        assert_eq!(resolved, root.join("album"));
        assert_eq!(folder("album").unwrap(), root.join("album"));
        assert_eq!(folder(".").unwrap(), root);
        assert_eq!(file("file.mp3").unwrap(), root.join("file.mp3"));

        let forbidden = AppError::forbidden("path is outside the library root");
        for raw in [
            outside.to_str().unwrap(),
            "../other",
            "../missing",
            "/definitely/not/here",
        ] {
            assert_eq!(folder(raw), Err(forbidden.clone()), "{raw}");
            assert_eq!(file(raw), Err(forbidden.clone()), "{raw}");
        }

        assert_eq!(
            folder("missing"),
            Err(AppError::not_found("folder not found"))
        );
        assert_eq!(
            file("missing.mp3"),
            Err(AppError::not_found("file not found"))
        );
        assert_eq!(
            folder("file.mp3"),
            Err(AppError::bad_request("path is not a folder"))
        );
        assert_eq!(
            file("album"),
            Err(AppError::bad_request("path is not a file"))
        );
        assert_eq!(
            file("notes.txt"),
            Err(AppError::bad_request("path is not a supported audio file"))
        );
        assert_eq!(
            folder("  "),
            Err(AppError::bad_request("missing parameter: path"))
        );
        assert_eq!(
            file("a\0b"),
            Err(AppError::bad_request("invalid parameter: path"))
        );
        assert_eq!(
            resolve(outside.to_str().unwrap(), None, Expect::Folder).unwrap(),
            dunce::canonicalize(&outside).unwrap()
        );
        assert!(
            !resolved.to_string_lossy().starts_with(r"\\?\"),
            "{}",
            resolved.display()
        );
    }

    #[test]
    fn scan_ignores_other_files_and_sorts_by_path() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("b/c")).unwrap();
        fs::write(dir.path().join("b/c/z.mp3"), b"not audio").unwrap();
        write_wav(&dir.path().join("a.wav"), Some("A"));
        fs::write(dir.path().join("notes.txt"), b"text").unwrap();

        let cache = TagCache::new(10);
        let files = scan(dir.path(), &cache).unwrap();
        let names: Vec<_> = files
            .iter()
            .map(|f| f.path.strip_prefix(dir.path()).unwrap().to_owned())
            .collect();
        assert_eq!(names, [PathBuf::from("a.wav"), PathBuf::from("b/c/z.mp3")]);
        assert_eq!(files[0].info.as_ref().unwrap().title.as_deref(), Some("A"));
        assert!(files[1].info.is_err());

        let (tracks, skipped) = tracks_and_skipped(&files);
        assert_eq!(tracks.len(), 1);
        assert_eq!(skipped.len(), 1);
        assert!(
            skipped[0]
                .reason
                .starts_with("the file could not be read as audio"),
            "{}",
            skipped[0].reason
        );
    }

    #[test]
    fn unchanged_files_are_not_parsed_again() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("song.wav");
        let other = dir.path().join("other.wav");
        write_wav(&song, Some("First"));
        write_wav(&other, None);

        let cache = TagCache::new(10);
        scan(dir.path(), &cache).unwrap();
        assert_eq!(cache.parse_count(), 2);
        scan(dir.path(), &cache).unwrap();
        assert_eq!(cache.parse_count(), 2, "nothing changed");

        // A different title changes the size, so the file is read again.
        write_wav(&song, Some("A much longer second title"));
        let files = scan(dir.path(), &cache).unwrap();
        assert_eq!(cache.parse_count(), 3);
        let titles: Vec<_> = files
            .iter()
            .map(|f| f.info.as_ref().unwrap().title.clone())
            .collect();
        assert_eq!(
            titles,
            [None, Some("A much longer second title".to_owned())]
        );

        let (_, info) = cache.read_path(&song).unwrap();
        assert!(info.is_ok());
        assert_eq!(cache.parse_count(), 3, "single reads use the cache too");
    }

    #[test]
    fn scans_report_progress_and_can_stop() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..4 {
            write_wav(&dir.path().join(format!("{index}.wav")), None);
        }
        let cache = TagCache::new(10);
        let mut seen = Vec::new();
        let files = scan_with_progress(dir.path(), &cache, |done, total| {
            seen.push((done, total));
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(files.len(), 4);
        assert_eq!(seen, [(0, 4), (1, 4), (2, 4), (3, 4), (4, 4)]);

        let files = scan_with_progress(dir.path(), &cache, |done, _| {
            if done == 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap();
        assert_eq!(files.len(), 2, "stopped after the second file");
    }

    #[test]
    fn file_names_give_a_number_and_a_title() {
        for (stem, number, title) in [
            ("03 - Digital Love", Some(3), "Digital Love"),
            ("12.Song", Some(12), "Song"),
            ("101 Song", Some(101), "Song"),
            ("07", Some(7), "07"),
            ("7 rings", None, "7 rings"),
            ("1999", None, "1999"),
            ("50Cent", None, "50Cent"),
            ("00 - Intro", None, "00 - Intro"),
            ("Été", None, "Été"),
        ] {
            assert_eq!(numbered_title(stem), (number, title), "{stem}");
        }
    }

    #[test]
    fn a_scan_can_show_every_file_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let write = |folder: &str, name: &str, album: &str| {
            let folder = dir.path().join(folder);
            fs::create_dir_all(&folder).unwrap();
            let path = folder.join(name);
            write_wav(&path, None);
            let mut tag = Tag::new(TagType::RiffInfo);
            tag.set_title(format!("Title of {name}"));
            tag.set_album(album.to_owned());
            tag.save_to_path(&path, WriteOptions::default()).unwrap();
        };
        for number in 1..=9 {
            write("one", &format!("0{number} - One.wav"), "First Album");
            write(
                "mixed",
                &format!("0{number} - Mix.wav"),
                &format!("Album {number}"),
            );
        }
        let is_edge = |file: &ScannedFile| {
            let name = file.path.file_name().unwrap().to_str().unwrap();
            name.starts_with("01") || name.starts_with("09")
        };
        let mut previews = Vec::new();
        let found = find_files(dir.path()).unwrap();
        let files = read_files(found, &TagCache::new(100), |step| {
            if step.done == 0 {
                previews.push((0, step.preview()));
            } else if step.folders_known {
                // Which other files were read by now depends on the readers: as if none was.
                let edges: Vec<_> = step
                    .files
                    .iter()
                    .map(|file| file.clone().filter(is_edge))
                    .collect();
                let read = edges.iter().flatten().count();
                let step = Step {
                    files: &edges,
                    ..step
                };
                previews.push((read, step.preview()));
            }
            ControlFlow::Continue(())
        });
        assert_eq!(files.len(), 18);
        assert!(files.is_sorted_by_key(|file| file.path.as_os_str().to_owned()));
        let [(0, nothing), (4, known)] = &previews[..] else {
            panic!(
                "{:?}",
                previews.iter().map(|(done, _)| done).collect::<Vec<_>>()
            );
        };
        assert!(
            nothing.is_empty(),
            "what is there is told after the first step"
        );
        assert_eq!(known.len(), 18);
        let (tracks, _) = tracks_and_skipped(known);
        let of = |end: &str| {
            let track = tracks
                .iter()
                .find(|track| track.path.replace('\\', "/").ends_with(end));
            let track = track.unwrap();
            (
                track.title.to_string(),
                track.album.as_deref().map(str::to_owned),
            )
        };
        let first = Some("First Album".to_owned());
        assert_eq!(
            of("one/01 - One.wav"),
            ("Title of 01 - One.wav".to_owned(), first.clone())
        );
        assert_eq!(of("one/05 - One.wav"), ("One".to_owned(), first));
        assert_eq!(of("mixed/05 - Mix.wav"), ("Mix".to_owned(), None));
    }

    #[test]
    fn saved_entries_are_used_while_files_are_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("song.wav");
        write_wav(&song, Some("Saved"));
        let first = TagCache::new(10);
        scan(dir.path(), &first).unwrap();
        let saved = first.entries();
        assert_eq!(saved.len(), 1);

        let second = TagCache::new(10);
        second.insert_entries(saved.clone());
        let files = scan(dir.path(), &second).unwrap();
        assert_eq!(second.parse_count(), 0, "the saved entry was used");
        assert_eq!(files[0].info, saved[0].info);

        let stale = CacheEntry {
            size: saved[0].size + 1,
            ..saved[0].clone()
        };
        let third = TagCache::new(10);
        third.insert_entries([stale]);
        scan(dir.path(), &third).unwrap();
        assert_eq!(third.parse_count(), 1, "a different size is read again");

        let full = TagCache::new(1);
        let other = CacheEntry {
            path: dir.path().join("other.wav"),
            ..saved[0].clone()
        };
        full.insert_entries([saved[0].clone(), other]);
        assert_eq!(full.len(), 1, "entries beyond the capacity are ignored");
    }

    #[test]
    fn the_tag_cache_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..5 {
            write_wav(&dir.path().join(format!("{index}.wav")), None);
        }
        let cache = TagCache::new(3);
        scan(dir.path(), &cache).unwrap();
        assert!(cache.len() <= 3, "{}", cache.len());
        assert!(!cache.is_empty());
    }
}
