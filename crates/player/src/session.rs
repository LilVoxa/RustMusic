//! The queue kept between runs, in `queue.json` next to the settings: the tracks (by path), the
//! play order, the current track and the position in it.
//!
//! It is saved when the track or the queue changes, when playback is paused or stopped, every
//! few seconds while music plays, and when the window closes; it is written next to its final
//! place and renamed, like the settings. At the next start it is restored, paused, when the
//! first scan has finished: tracks that are no longer in the library are dropped, and when the
//! current track is gone the tracks after it are kept with none of them current.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustmusic_core::models::Track;
use serde::{Deserialize, Serialize};

use crate::playback::{Playback, Status};
use crate::settings::write_atomically;

/// How often the queue is saved while music plays (for the position).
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
            tracks: items.iter().map(|track| track.path.clone()).collect(),
            order: order.to_vec(),
            position,
            elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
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
        serde_json::from_str(&text)
            .inspect_err(|error| log::warn!("damaged queue file {}: {error}", path.display()))
            .ok()
    }

    /// Writes the file through a temporary file in the same folder.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let text = serde_json::to_string(self).map_err(io::Error::other)?;
        write_atomically(path, text.as_bytes())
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

/// Decides when the queue is saved: when it changed, when playback changed between playing,
/// paused and stopped, and every [`SAVE_EVERY`] while music plays.
#[derive(Debug, Default)]
pub struct SaveSchedule {
    last: Option<(u64, Status)>,
    saved_at: Option<Instant>,
}

impl SaveSchedule {
    /// Whether to save now, given the queue's revision and the playback status. When it says
    /// yes, it counts as saved.
    pub fn due(&mut self, revision: u64, status: Status, now: Instant) -> bool {
        let changed = self.last != Some((revision, status));
        let periodic = status == Status::Playing
            && self
                .saved_at
                .is_none_or(|saved| now.saturating_duration_since(saved) >= SAVE_EVERY);
        if changed || periodic {
            self.last = Some((revision, status));
            self.saved_at = Some(now);
            true
        } else {
            false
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
            tracks: names.iter().map(|name| track(name).path).collect(),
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
            .map(|&index| restored.tracks[index].title.clone())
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
        assert!(schedule.due(1, Status::Stopped, start), "the first time");
        assert!(!schedule.due(1, Status::Stopped, start + Duration::from_secs(60)));
        assert!(schedule.due(2, Status::Stopped, start), "the queue changed");
        assert!(schedule.due(2, Status::Playing, start), "started");
        assert!(!schedule.due(2, Status::Playing, start + Duration::from_secs(2)));
        assert!(schedule.due(2, Status::Playing, start + SAVE_EVERY));
        assert!(
            schedule.due(2, Status::Paused, start + SAVE_EVERY),
            "paused"
        );
        assert!(!schedule.due(2, Status::Paused, start + Duration::from_secs(600)));
        assert!(schedule.due(3, Status::Paused, start + Duration::from_secs(600)));
    }
}
