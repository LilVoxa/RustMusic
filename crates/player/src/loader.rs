//! Scanning the music folder on a background thread, with progress, using the shared library
//! code (walk, tags, grouping) and the library cache file.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use rustmusic_core::error::AppError;
use rustmusic_core::grouping::{self, Library};
use rustmusic_core::library::{self, ScannedFile, Step, TagCache};
use rustmusic_core::models::Skipped;

use crate::audio::Repaint;
use crate::library_cache;

/// Shortest time between two progress messages.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// When the files found are shown for the first time, while there is no library yet: a scan
/// that takes less is not worth showing twice.
#[cfg(not(test))]
const FIRST_PART_AFTER: Duration = Duration::from_millis(150);
#[cfg(test)]
const FIRST_PART_AFTER: Duration = Duration::ZERO;

/// A scanned library.
#[derive(Debug, Clone, Default)]
pub struct LoadedLibrary {
    /// The canonical music folder.
    pub root: PathBuf,
    pub library: Library,
    /// Files with an audio extension that could not be read.
    pub skipped: Vec<Skipped>,
}

impl LoadedLibrary {
    /// Groups scanned files.
    pub fn from_files<'a>(root: PathBuf, files: impl IntoIterator<Item = &'a ScannedFile>) -> Self {
        let (tracks, skipped) = library::tracks_and_skipped(files);
        Self {
            root,
            library: grouping::build(tracks),
            skipped,
        }
    }
}

/// What the scan reports.
#[derive(Debug)]
pub enum LoaderEvent {
    /// The library as saved in the cache file, shown while the folder is checked.
    Cached(LoadedLibrary),
    /// Every file of a folder never scanned before, shown while the scan goes on: those not
    /// read yet by their name and folder (see [`Step::preview`]).
    Partial(LoadedLibrary),
    /// `done` of `total` files read.
    Progress { done: usize, total: usize },
    /// The scan is complete.
    Finished(LoadedLibrary),
    /// The folder is missing or cannot be read.
    Failed(String),
}

/// A scan running on its own thread. Dropping it asks the scan to stop.
pub struct Loader {
    events: Receiver<LoaderEvent>,
    cancel: Arc<AtomicBool>,
}

impl Loader {
    /// Starts scanning `root`. With `show_cached`, the library saved in the cache file is
    /// reported first, so that it shows at once.
    pub fn start(
        root: PathBuf,
        cache_file: Option<PathBuf>,
        tags: Arc<TagCache>,
        show_cached: bool,
        repaint: Repaint,
    ) -> Self {
        let (sender, events) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let job = Job {
            root,
            cache_file,
            tags,
            show_cached,
            cancel: Arc::clone(&cancel),
            sender,
            repaint,
        };
        let spawned = std::thread::Builder::new()
            .name("rustmusic-scan".to_owned())
            .spawn(move || job.run());
        if let Err(error) = spawned {
            log::error!("cannot start the scan: {error}");
            let (sender, failed) = mpsc::channel();
            let _ = sender.send(LoaderEvent::Failed(
                "The music folder could not be scanned.".to_owned(),
            ));
            return Self {
                events: failed,
                cancel,
            };
        }
        Self { events, cancel }
    }

    /// The events reported since the last call.
    pub fn poll(&self) -> Vec<LoaderEvent> {
        self.events.try_iter().collect()
    }

    /// Asks the scan to stop as soon as possible.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.cancel();
    }
}

struct Job {
    root: PathBuf,
    cache_file: Option<PathBuf>,
    tags: Arc<TagCache>,
    show_cached: bool,
    cancel: Arc<AtomicBool>,
    sender: Sender<LoaderEvent>,
    repaint: Repaint,
}

impl Job {
    fn send(&self, event: LoaderEvent) {
        // The window may be gone; then nobody needs the answer.
        let _ = self.sender.send(event);
        (self.repaint)();
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn run(self) {
        let started = Instant::now();
        let root = match check_folder(&self.root) {
            Ok(root) => root,
            Err(message) => {
                self.send(LoaderEvent::Failed(message));
                return;
            }
        };

        // The folder is walked while the saved library is read and shown.
        let walk = {
            let root = root.clone();
            std::thread::spawn(move || library::find_files(&root))
        };
        let parsed_before = self.tags.parse_count();
        let mut in_file = 0;
        let mut cached = None;
        if let Some(cache_file) = &self.cache_file
            && self.tags.is_empty()
        {
            let saved = library_cache::load(cache_file, &root);
            if self.show_cached && !saved.is_empty() {
                let mut files: Vec<ScannedFile> = saved
                    .iter()
                    .map(|entry| ScannedFile {
                        path: entry.path.clone(),
                        size: entry.size,
                        modified: Some(entry.modified),
                        info: entry.info.clone(),
                    })
                    .collect();
                files.sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));
                let loaded = LoadedLibrary::from_files(root.clone(), &files);
                cached = Some(loaded.clone());
                self.send(LoaderEvent::Cached(loaded));
            }
            in_file = saved.len();
            self.tags.insert_entries(saved);
        }
        if self.cancelled() {
            return;
        }

        let found = match walk.join().unwrap_or(Err(AppError::Internal)) {
            Ok(found) => found,
            Err(error) => {
                log::warn!("cannot scan {}: {error}", root.display());
                self.send(LoaderEvent::Failed(format!(
                    "The music folder {} could not be read.",
                    root.display()
                )));
                return;
            }
        };
        let mut last_progress: Option<Instant> = None;
        // Only while the page is empty: a library on screen is replaced once, at the end.
        let mut next_part =
            (self.show_cached && cached.is_none()).then(|| Instant::now() + FIRST_PART_AFTER);
        let files = library::read_files(found, &self.tags, |step: Step<'_>| {
            if self.cancelled() {
                return ControlFlow::Break(());
            }
            let (done, total) = (step.done, step.total);
            let now = Instant::now();
            let due = next_part.is_some_and(|at| now >= at || step.folders_known);
            if (1..total).contains(&done) && due {
                let part = LoadedLibrary::from_files(root.clone(), &step.preview());
                self.send(LoaderEvent::Partial(part));
                // Further and further apart, so that showing them never takes much of the scan.
                let wait = started.elapsed().max(now.elapsed() * 10);
                next_part = Some(Instant::now() + wait);
            }
            let due = last_progress.is_none_or(|last| last.elapsed() >= PROGRESS_INTERVAL);
            if due || done == total {
                last_progress = Some(Instant::now());
                self.send(LoaderEvent::Progress { done, total });
            }
            ControlFlow::Continue(())
        });
        if self.cancelled() {
            return;
        }
        // Nothing read again and nothing gone: the file already says all this.
        let unchanged = in_file > 0
            && self.tags.parse_count() == parsed_before
            && files.len() == in_file
            && self.tags.len() == in_file;
        if unchanged {
            self.tags.clear();
        } else if let Some(cache_file) = &self.cache_file {
            match library_cache::save(cache_file, &root, &self.tags.entries()) {
                // The next scan finds them in the file.
                Ok(()) => self.tags.clear(),
                Err(error) => log::warn!(
                    "cannot save the library cache {}: {error}",
                    cache_file.display()
                ),
            }
        }
        let loaded = match cached {
            Some(cached) if unchanged => cached,
            _ => LoadedLibrary::from_files(root, &files),
        };
        log::info!(
            "scan finished: {} tracks, {} albums, {} files skipped",
            loaded.library.tracks.len(),
            loaded.library.albums.len(),
            loaded.skipped.len()
        );
        self.send(LoaderEvent::Finished(loaded));
    }
}

/// The canonical form of the music folder, or a message for the listener.
pub fn check_folder(root: &Path) -> Result<PathBuf, String> {
    match dunce::canonicalize(root) {
        Ok(canonical) if canonical.is_dir() => Ok(canonical),
        Ok(_) => Err(format!("{} is not a folder.", root.display())),
        Err(_) => Err(format!(
            "The music folder {} cannot be found.",
            root.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for_end(loader: &Loader) -> Vec<LoaderEvent> {
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            for event in loader.poll() {
                let end = matches!(event, LoaderEvent::Finished(_) | LoaderEvent::Failed(_));
                events.push(event);
                if end {
                    return events;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the scan did not finish: {events:?}");
    }

    fn no_repaint() -> Repaint {
        Arc::new(|| {})
    }

    #[test]
    fn a_folder_is_scanned_with_progress_and_cached() {
        let music = tempfile::tempdir().unwrap();
        let summary = crate::fixture::write_library(music.path(), false).unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let cache_file = cache_dir.path().join("library-cache.json");

        let loader = Loader::start(
            music.path().to_path_buf(),
            Some(cache_file.clone()),
            Arc::new(TagCache::new(1000)),
            true,
            no_repaint(),
        );
        let events = wait_for_end(&loader);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, LoaderEvent::Progress { done, total } if done == total && *total > 0))
        );
        let Some(LoaderEvent::Finished(loaded)) = events.last() else {
            panic!("{events:?}");
        };
        // Every file shows while they are read, also those that turn out to be broken.
        let part = events.iter().find_map(|event| match event {
            LoaderEvent::Partial(part) => Some(part.library.tracks.len()),
            _ => None,
        });
        assert_eq!(part, Some(summary.tracks + summary.broken));
        assert_eq!(loaded.library.tracks.len(), summary.tracks);
        assert_eq!(loaded.skipped.len(), summary.broken);
        assert!(cache_file.exists());

        // The next start shows the cached library first and reads nothing again.
        let tags = Arc::new(TagCache::new(1000));
        let loader = Loader::start(
            music.path().to_path_buf(),
            Some(cache_file),
            Arc::clone(&tags),
            true,
            no_repaint(),
        );
        let events = wait_for_end(&loader);
        let Some(LoaderEvent::Cached(cached)) = events.first() else {
            panic!("{events:?}");
        };
        assert_eq!(cached.library.tracks.len(), summary.tracks);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, LoaderEvent::Partial(_))),
            "a library on screen is not replaced by a part of it"
        );
        let Some(LoaderEvent::Finished(again)) = events.last() else {
            panic!("{events:?}");
        };
        assert_eq!(again.library, loaded.library);
        assert_eq!(tags.parse_count(), 0);
    }

    #[test]
    fn a_missing_folder_fails_with_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let loader = Loader::start(
            dir.path().join("gone"),
            None,
            Arc::new(TagCache::new(10)),
            true,
            no_repaint(),
        );
        let events = wait_for_end(&loader);
        let Some(LoaderEvent::Failed(message)) = events.last() else {
            panic!("{events:?}");
        };
        assert!(message.contains("cannot be found"), "{message}");
    }
}
