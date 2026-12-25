//! The queue kept between runs, in `queue.json` next to the settings: the tracks (by path), the
//! play order, the current track and the position in it.
//!
//! It is saved when the track or the queue changes, when playback is paused or stopped, and when
//! the window closes; it is written next to its final place and renamed, like the settings.
//! Every few seconds while music plays, only the position is saved, in a small file of its own:
//! a queue can hold thousands of tracks. At the next start it is restored, paused, when the
//! first scan has finished: tracks that are no longer in the library are dropped, and when the
//! current track is gone the tracks after it are kept with none of them current.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustmusic_core::models::Track;
use serde::{Deserialize, Serialize};

use crate::playback::{Playback, Status};
use crate::settings::write_atomically;

/// How often the position is saved while music plays.
pub const SAVE_EVERY: Duration = Duration::from_secs(5);

/// The queue as written to `queue.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedQueue {
    /// The tracks in list order, by path.
    pub tracks: Vec<String>,
    /// The play order: indexes into `tracks`.
    pub order: Vec<usize>,
    /// Index into `order` of the current track, if any.
    pub position: Option<usize>,
    /// The position in the current track, in milliseconds.
    pub elapsed_ms: u64,
}

/// The position in the current track, as written while music plays.
#[derive(Debug, Serialize, Deserialize)]
struct SavedPosition {
    /// The path of the track it is a position in.
    track: String,
    elapsed_ms: u64,
}

/// The file of the position, next to the queue's.
fn position_file(queue_file: &Path) -> PathBuf {
    queue_file.with_extension("position.json")
}

/// Saves only the position in the current track; [`SavedQueue::load`] puts it in the queue.
pub fn save_position(queue_file: &Path, playback: &Playback) -> io::Result<()> {
    let Some(track) = playback.current() else {
        return Ok(());
    };
    let position = SavedPosition {
        track: track.path.to_string(),
        elapsed_ms: millis(playback.position()),
    };
    let text = serde_json::to_string(&position).map_err(io::Error::other)?;
    write_atomically(&position_file(queue_file), text.as_bytes())
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// A saved queue matched against the library, ready for [`Playback::restore`].
#[derive(Debug, Clone, PartialEq)]
pub struct RestoredQueue {
    pub tracks: Vec<Arc<Track>>,
    pub order: Vec<usize>,
    pub position: Option<usize>,
    pub elapsed: Duration,
}

impl SavedQueue {
    /// The queue of `playback` as it is now.
    pub fn of(playback: &Playback) -> Self {
        let (items, order, position) = playback.queue().parts();
        let elapsed = if playback.current().is_some() {
            playback.position()
        } else {
            Duration::ZERO
        };
        Self {
            tracks: items.iter().map(|track| track.path.to_string()).collect(),
            order: order.to_vec(),
            position,
            elapsed_ms: millis(elapsed),
        }
    }

    /// Reads the file; `None` when it is missing, unreadable or damaged (a damaged file is
    /// only logged: the queue is not worth a message).
    pub fn load(path: &Path) -> Option<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => {
                log::warn!("cannot read {}: {error}", path.display());
                return None;
            }
        };
        let mut queue: Self = serde_json::from_str(&text)
            .inspect_err(|error| log::warn!("damaged queue file {}: {error}", path.display()))
            .ok()?;
        // Newer than the queue: saving the queue removes it.
        if let Some(position) = fs::read_to_string(position_file(path))
            .ok()
            .and_then(|text| serde_json::from_str::<SavedPosition>(&text).ok())
            && queue.current() == Some(position.track.as_str())
        {
            queue.elapsed_ms = position.elapsed_ms;
        }
        Some(queue)
    }

    /// The path of the current track.
    fn current(&self) -> Option<&str> {
        let index = *self.order.get(self.position?)?;
        self.tracks.get(index).map(String::as_str)
    }

    /// Writes the file through a temporary file in the same folder.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let text = serde_json::to_string(self).map_err(io::Error::other)?;
        write_atomically(path, text.as_bytes())?;
        match fs::remove_file(position_file(path)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Matches the saved tracks with the library (`lookup` finds a track by path). Tracks that
    /// are gone are dropped. When the current track is gone, the tracks that came after it are
    /// kept, with none current. `None` when nothing is left.
    pub fn resolve(&self, lookup: impl Fn(&str) -> Option<Arc<Track>>) -> Option<RestoredQueue> {
        let count = self.tracks.len();
        let found: Vec<Option<Arc<Track>>> = self.tracks.iter().map(|path| lookup(path)).collect();
        // The saved play order, or the list order when it is not a permutation.
        let mut seen = vec![false; count];
        let valid = self.order.len() == count
            && self.order.iter().all(|&index| match seen.get_mut(index) {
                Some(flag) if !*flag => {
                    *flag = true;
                    true
                }
                _ => false,
            });
        let order: Vec<usize> = if valid {
            self.order.clone()
        } else {
            (0..count).collect()
        };
        let position = self.position.filter(|&position| position < count);
        let current = position.and_then(|position| order.get(position).copied());
        let current_found =
            current.is_some_and(|index| found.get(index).is_some_and(Option::is_some));

        // Which slots of the play order are kept.
        let first_kept_slot = match (current, current_found) {
            // The current track is gone: only what came after it.
            (Some(_), false) => position.map_or(0, |position| position + 1),
            _ => 0,
        };
        let kept_slots: Vec<usize> = order
            .iter()
            .enumerate()
            .skip(first_kept_slot)
            .filter(|&(_, &index)| found.get(index).is_some_and(Option::is_some))
            .map(|(_, &index)| index)
            .collect();
        if kept_slots.is_empty() {
            return None;
        }

        // New list indexes, in the old list order.
        let mut keep = vec![false; count];
        for &index in &kept_slots {
            if let Some(flag) = keep.get_mut(index) {
                *flag = true;
            }
        }
        let mut new_index = vec![None; count];
        let mut tracks = Vec::with_capacity(kept_slots.len());
        for (index, track) in found.into_iter().enumerate() {
            if keep.get(index).copied().unwrap_or(false)
                && let Some(track) = track
            {
                if let Some(slot) = new_index.get_mut(index) {
                    *slot = Some(tracks.len());
                }
                tracks.push(track);
            }
        }
        let new_order: Vec<usize> = kept_slots
            .iter()
            .filter_map(|&index| new_index.get(index).copied().flatten())
            .collect();
        let (new_position, elapsed) = if current_found {
            let current_new = current.and_then(|index| new_index.get(index).copied().flatten());
            (
                current_new.and_then(|new| new_order.iter().position(|&index| index == new)),
                Duration::from_millis(self.elapsed_ms),
            )
        } else {
            (None, Duration::ZERO)
        };
        Some(RestoredQueue {
            tracks,
            order: new_order,
            position: new_position,
            elapsed,
        })
    }
}

/// What to save now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Save {
    Queue,
    /// Only the position in the current track.
    Position,
}

/// Decides when the queue is saved: when it changed and when playback changed between playing,
/// paused and stopped; and its position every [`SAVE_EVERY`] while music plays.
#[derive(Debug, Default)]
pub struct SaveSchedule {
    last: Option<(u64, Status)>,
    saved_at: Option<Instant>,
}

impl SaveSchedule {
    /// What to save now, given the queue's revision and the playback status. What it answers
    /// counts as saved.
    pub fn due(&mut self, revision: u64, status: Status, now: Instant) -> Option<Save> {
        let changed = self.last != Some((revision, status));
        let periodic = status == Status::Playing
            && self
                .saved_at
                .is_none_or(|saved| now.saturating_duration_since(saved) >= SAVE_EVERY);
        if changed || periodic {
            self.last = Some((revision, status));
            self.saved_at = Some(now);
        }
        if changed {
            Some(Save::Queue)
        } else {
            periodic.then_some(Save::Position)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustmusic_core::library::{FileInfo, track_from};

    fn track(name: &str) -> Track {
        let info = FileInfo {
            title: Some(name.to_uppercase()),
            duration_ms: Some(200_000),
            ..FileInfo::default()
        };
        track_from(Path::new(&format!("/m/{name}.mp3")), 1, &info)
    }

    fn saved(names: &[&str], order: &[usize], position: Option<usize>) -> SavedQueue {
        SavedQueue {
            tracks: names
                .iter()
                .map(|name| track(name).path.to_string())
                .collect(),
            order: order.to_vec(),
            position,
            elapsed_ms: 61_500,
        }
    }

    /// A library holding the tracks named, looked up by path.
    fn library(names: &[&str]) -> impl Fn(&str) -> Option<Arc<Track>> {
        let tracks: Vec<Arc<Track>> = names.iter().map(|name| Arc::new(track(name))).collect();
        move |path| tracks.iter().find(|track| track.path == path).cloned()
    }

    fn titles(restored: &RestoredQueue) -> Vec<String> {
        restored
            .order
            .iter()
            .map(|&index| restored.tracks[index].title.to_string())
            .collect()
    }

    #[test]
    fn a_queue_is_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/queue.json");
        let queue = saved(&["a", "b", "c"], &[2, 0, 1], Some(1));
        queue.save(&path).unwrap();
        assert_eq!(SavedQueue::load(&path), Some(queue));
        assert!(!path.with_extension("json.tmp").exists());
        assert_eq!(SavedQueue::load(&dir.path().join("missing.json")), None);
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(SavedQueue::load(&path), None, "damaged");
        std::fs::write(&path, r#"{"tracks": ["/m/a.mp3"], "future": true}"#).unwrap();
        let partial = SavedQueue::load(&path).unwrap();
        assert_eq!(partial.position, None);
        assert_eq!(partial.elapsed_ms, 0);
    }

    #[test]
    fn everything_found_is_restored_as_it_was() {
        let queue = saved(&["a", "b", "c", "d"], &[2, 0, 3, 1], Some(1));
        let restored = queue.resolve(library(&["a", "b", "c", "d"])).unwrap();
        assert_eq!(titles(&restored), ["C", "A", "D", "B"]);
        assert_eq!(restored.position, Some(1));
        assert_eq!(restored.elapsed, Duration::from_millis(61_500));
    }

    #[test]
    fn tracks_that_are_gone_are_dropped() {
        let queue = saved(&["a", "b", "c", "d", "e"], &[0, 1, 2, 3, 4], Some(2));
        let restored = queue.resolve(library(&["a", "c", "e"])).unwrap();
        assert_eq!(titles(&restored), ["A", "C", "E"]);
        assert_eq!(restored.position, Some(1), "still on C");
        assert_eq!(restored.elapsed, Duration::from_millis(61_500));
        assert_eq!(restored.order, [0, 1, 2]);
    }

    #[test]
    fn when_the_current_track_is_gone_the_rest_is_kept_with_none_current() {
        let queue = saved(&["a", "b", "c", "d", "e"], &[4, 2, 0, 3, 1], Some(2));
        // Current is "a" (play order E, C, A, D, B); it is gone, and so is "b".
        let restored = queue.resolve(library(&["b2", "c", "d", "e"])).unwrap();
        assert_eq!(titles(&restored), ["D"], "only what came after it");
        assert_eq!(restored.position, None);
        assert_eq!(restored.elapsed, Duration::ZERO);

        let last = saved(&["a", "b"], &[0, 1], Some(1));
        assert_eq!(last.resolve(library(&["a"])), None, "nothing after it");
    }

    #[test]
    fn a_queue_without_a_current_track_keeps_everything_found() {
        let queue = saved(&["a", "b", "c"], &[0, 1, 2], None);
        let restored = queue.resolve(library(&["a", "c"])).unwrap();
        assert_eq!(titles(&restored), ["A", "C"]);
        assert_eq!(restored.position, None);
    }

    #[test]
    fn a_damaged_order_falls_back_to_the_list_order() {
        let queue = saved(&["a", "b", "c"], &[0, 0, 7], Some(1));
        let restored = queue.resolve(library(&["a", "b", "c"])).unwrap();
        assert_eq!(titles(&restored), ["A", "B", "C"]);
        assert_eq!(restored.position, Some(1));
        let past = saved(&["a", "b"], &[0, 1], Some(5));
        assert_eq!(past.resolve(library(&["a", "b"])).unwrap().position, None);
        assert_eq!(SavedQueue::default().resolve(library(&["a"])), None);
    }

    #[test]
    fn the_queue_is_saved_on_changes_and_every_few_seconds_while_playing() {
        let start = Instant::now();
        let mut schedule = SaveSchedule::default();
        let mut due = |revision, status, seconds| {
            schedule.due(revision, status, start + Duration::from_secs(seconds))
        };
        let every = SAVE_EVERY.as_secs();
        assert_eq!(due(1, Status::Stopped, 0), Some(Save::Queue), "first");
        assert_eq!(due(1, Status::Stopped, 60), None);
        assert_eq!(due(2, Status::Stopped, 0), Some(Save::Queue), "changed");
        assert_eq!(due(2, Status::Playing, 0), Some(Save::Queue), "started");
        assert_eq!(due(2, Status::Playing, 2), None);
        assert_eq!(due(2, Status::Playing, every), Some(Save::Position));
        assert_eq!(due(2, Status::Paused, every), Some(Save::Queue), "paused");
        assert_eq!(due(2, Status::Paused, 600), None);
        assert_eq!(due(3, Status::Paused, 600), Some(Save::Queue));
    }

    #[test]
    fn the_position_saved_while_playing_is_used_for_its_track_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queue.json");
        let queue = saved(&["a", "b"], &[1, 0], Some(0));
        queue.save(&path).unwrap();
        let write = |name: &str| {
            let position = SavedPosition {
                track: track(name).path.to_string(),
                elapsed_ms: 90_000,
            };
            fs::write(
                position_file(&path),
                serde_json::to_string(&position).unwrap(),
            )
            .unwrap();
        };
        write("b");
        assert_eq!(SavedQueue::load(&path).unwrap().elapsed_ms, 90_000);
        write("a");
        assert_eq!(SavedQueue::load(&path).unwrap().elapsed_ms, 61_500);
        write("b");
        queue.save(&path).unwrap();
        assert_eq!(
            SavedQueue::load(&path).unwrap(),
            queue,
            "the queue is newer"
        );
    }
}
