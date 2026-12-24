//! What was played: how often and when last, kept on this computer only.
//!
//! It feeds "Recently Played" and "Most Played" on the home page. The file, `history.json`
//! next to the settings, maps each track's path to its play count and the time it was last
//! played; it is written like the settings, next to its final place and renamed. A track
//! counts as played once it has been heard for 30 seconds or half its length (see
//! [`Listening`]).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::settings::write_atomically;

pub const FILE: &str = "history.json";
/// Most tracks kept; the ones not played for the longest go first.
pub const MAX_TRACKS: usize = 5_000;
/// The version written in the file, for a later change of format.
const VERSION: u32 = 1;

/// How often a track was played and when last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Play {
    pub count: u32,
    /// Unix seconds.
    pub last: u64,
}

/// The file as written. A `BTreeMap` keeps the output sorted, so it does not change for nothing.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    version: u32,
    #[serde(default)]
    tracks: BTreeMap<String, Play>,
}

/// The plays of every track, by path.
#[derive(Debug, Default)]
pub struct PlayHistory {
    plays: HashMap<String, Play>,
    revision: u64,
    dirty: bool,
    file: Option<PathBuf>,
}

impl PlayHistory {
    /// Reads the file; a missing one is an empty history, a damaged one too, with a logged
    /// warning (and the damaged file is kept beside it as `history.json.damaged`, so a later
    /// save does not lose it). A file that cannot be read, or that a newer version wrote, is
    /// left alone: this run then counts in memory only.
    pub fn load(file: Option<PathBuf>) -> Self {
        let read = file.as_deref().map(read).unwrap_or(Read {
            plays: HashMap::new(),
            keep: false,
        });
        Self {
            plays: read.plays,
            revision: 0,
            dirty: false,
            file: file.filter(|_| !read.keep),
        }
    }

    pub fn record(&mut self, path: &str, now: u64) {
        let play = self
            .plays
            .entry(path.to_owned())
            .or_insert(Play { count: 0, last: 0 });
        play.count = play.count.saturating_add(1);
        play.last = play.last.max(now);
        self.trim();
        self.changed();
    }

    /// Grows with every change, for caches.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_empty(&self) -> bool {
        self.plays.is_empty()
    }

    pub fn play(&self, path: &str) -> Option<&Play> {
        self.plays.get(path)
    }

    /// Paths, latest first.
    pub fn recent(&self) -> Vec<&str> {
        let mut entries: Vec<(&String, &Play)> = self.plays.iter().collect();
        // The path breaks ties so that the order does not change from one call to the next.
        entries.sort_by(|a, b| b.1.last.cmp(&a.1.last).then_with(|| a.0.cmp(b.0)));
        entries.into_iter().map(|(path, _)| path.as_str()).collect()
    }

    /// Paths, most played first, then latest first.
    pub fn most_played(&self) -> Vec<&str> {
        let mut entries: Vec<(&String, &Play)> = self.plays.iter().collect();
        entries.sort_by(|a, b| {
            b.1.count
                .cmp(&a.1.count)
                .then_with(|| b.1.last.cmp(&a.1.last))
                .then_with(|| a.0.cmp(b.0))
        });
        entries.into_iter().map(|(path, _)| path.as_str()).collect()
    }

    /// Forgets everything and empties the file.
    pub fn clear(&mut self) {
        self.plays.clear();
        self.changed();
        self.save();
    }

    /// Writes when something changed. A failure is logged and tried again at the next save.
    pub fn save(&mut self) {
        if !self.dirty {
            return;
        }
        let Some(file) = &self.file else {
            self.dirty = false;
            return;
        };
        let saved = Saved {
            version: VERSION,
            tracks: self
                .plays
                .iter()
                .map(|(path, play)| (path.clone(), *play))
                .collect(),
        };
        let result = serde_json::to_vec(&saved)
            .map_err(io::Error::other)
            .and_then(|bytes| write_atomically(file, &bytes));
        match result {
            Ok(()) => self.dirty = false,
            Err(error) => log::warn!("cannot write {}: {error}", file.display()),
        }
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.dirty = true;
    }

    /// Drops the tracks not played for the longest when there are too many.
    fn trim(&mut self) {
        if self.plays.len() <= MAX_TRACKS {
            return;
        }
        let mut entries: Vec<(String, u64)> = self
            .plays
            .iter()
            .map(|(path, play)| (path.clone(), play.last))
            .collect();
        entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        let extra = self.plays.len().saturating_sub(MAX_TRACKS);
        for (path, _) in entries.into_iter().take(extra) {
            self.plays.remove(&path);
        }
    }
}

/// What the file held, and whether the file must be left as it is.
struct Read {
    plays: HashMap<String, Play>,
    keep: bool,
}

/// Reads the history file. A damaged file is moved aside rather than lost.
fn read(path: &Path) -> Read {
    let with = |plays, keep| Read { plays, keep };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return with(HashMap::new(), false);
        }
        Err(error) => {
            log::warn!("cannot read {}: {error}", path.display());
            return with(HashMap::new(), true);
        }
    };
    match serde_json::from_slice::<Saved>(&bytes) {
        Ok(saved) => {
            let newer = saved.version > VERSION;
            if newer {
                log::warn!("{} is from a newer version", path.display());
            }
            let mut history = PlayHistory {
                plays: saved.tracks.into_iter().collect(),
                ..PlayHistory::default()
            };
            // A file edited by hand may hold more than the limit.
            history.trim();
            with(history.plays, newer)
        }
        Err(error) => {
            log::warn!("damaged history file {}: {error}", path.display());
            let mut aside = path.as_os_str().to_owned();
            aside.push(".damaged");
            let moved = fs::rename(path, PathBuf::from(&aside))
                .inspect_err(|error| log::warn!("cannot keep the damaged history file: {error}"))
                .is_ok();
            with(HashMap::new(), !moved)
        }
    }
}

/// How long a track must be heard to count, at most.
const ENOUGH: Duration = Duration::from_secs(30);
/// The most listening time one tick adds: a computer that slept, or a window that ticks
/// rarely, must not count time nobody heard.
const MAX_STEP: Duration = Duration::from_secs(5);
/// A position that goes back to near the start, from this far on, means the track started
/// again (repeat one, "previous" restarting it, stop then play).
const RESTART_JUMP: Duration = Duration::from_secs(3);

/// The track being played, as seen on one tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heard<'a> {
    /// `Track.path`.
    pub path: &'a str,
    /// `Playback::queue().position()`: the same track at another place in the queue is
    /// another start.
    pub slot: Option<usize>,
    /// `Playback::position()`, to notice the track starting again.
    pub position: Duration,
    /// `Playback::duration()`.
    pub length: Option<Duration>,
    /// `Playback::is_playing()`.
    pub playing: bool,
}

/// Notices when the playing track has been heard long enough to count: 30 seconds or half of
/// it, whichever comes first, once per start of the track. Only time that passes while
/// playing counts, so seeking forward does not.
#[derive(Debug, Default)]
pub struct Listening {
    current: Option<Current>,
}

#[derive(Debug)]
struct Current {
    path: String,
    slot: Option<usize>,
    position: Duration,
    heard: Duration,
    counted: bool,
    /// The last tick while playing; `None` while paused, so a pause adds nothing.
    playing_since: Option<Instant>,
}

impl Listening {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called on every tick with the track being played, if any. Returns true once per start
    /// of the track, when it has been heard long enough.
    pub fn tick(&mut self, playing: Option<Heard<'_>>, now: Instant) -> bool {
        let Some(heard) = playing else {
            self.current = None;
            return false;
        };
        let started_again = match &self.current {
            Some(current) => {
                // A short track that repeats never gets far enough for the whole jump.
                let jump = heard
                    .length
                    .map_or(RESTART_JUMP, |length| (length / 2).min(RESTART_JUMP));
                let back = heard.position < current.position;
                // The place in the queue also changes when a track before it is removed or
                // the queue is shuffled: only one that starts over is another start.
                current.path != heard.path
                    || (current.slot != heard.slot && back)
                    || (heard.position < RESTART_JUMP && heard.position + jump <= current.position)
            }
            None => true,
        };
        if started_again {
            self.current = Some(Current {
                path: heard.path.to_owned(),
                slot: heard.slot,
                position: heard.position,
                heard: Duration::ZERO,
                counted: false,
                playing_since: None,
            });
        }
        let Some(current) = &mut self.current else {
            return false;
        };
        current.position = heard.position;
        current.slot = heard.slot;
        if !heard.playing {
            current.playing_since = None;
            return false;
        }
        if let Some(since) = current.playing_since {
            current.heard += now.saturating_duration_since(since).min(MAX_STEP);
        }
        current.playing_since = Some(now);
        let needed = heard
            .length
            .map_or(ENOUGH, |length| (length / 2).min(ENOUGH));
        if !current.counted && current.heard >= needed {
            current.counted = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn saves_and_loads_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let mut history = PlayHistory::load(Some(file.clone()));
        assert!(history.is_empty());
        history.record("b.flac", 10);
        history.record("a.flac", 20);
        history.record("a.flac", 30);
        history.save();
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(
            text,
            r#"{"version":1,"tracks":{"a.flac":{"count":2,"last":30},"b.flac":{"count":1,"last":10}}}"#
        );
        let loaded = PlayHistory::load(Some(file));
        assert_eq!(loaded.play("a.flac"), Some(&Play { count: 2, last: 30 }));
        assert_eq!(loaded.play("b.flac"), Some(&Play { count: 1, last: 10 }));
    }

    #[test]
    fn a_damaged_file_is_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        fs::write(&file, "{not json").unwrap();
        let mut history = PlayHistory::load(Some(file.clone()));
        assert!(history.is_empty());
        let aside = dir.path().join("history.json.damaged");
        assert_eq!(fs::read_to_string(&aside).unwrap(), "{not json");
        history.record("a.flac", 1);
        history.save();
        assert_eq!(fs::read_to_string(&aside).unwrap(), "{not json");
        assert!(PlayHistory::load(Some(file)).play("a.flac").is_some());
    }

    #[test]
    fn a_missing_file_is_an_empty_history() {
        let dir = tempfile::tempdir().unwrap();
        let history = PlayHistory::load(Some(dir.path().join(FILE)));
        assert!(history.is_empty());
    }

    #[test]
    fn keeps_the_latest_tracks() {
        let mut history = PlayHistory::load(None);
        for n in 0..=MAX_TRACKS as u64 {
            history.record(&format!("{n}.flac"), n + 100);
        }
        assert_eq!(history.plays.len(), MAX_TRACKS);
        assert!(history.play("0.flac").is_none());
        assert!(history.play("1.flac").is_some());
        assert!(history.play(&format!("{MAX_TRACKS}.flac")).is_some());
    }

    #[test]
    fn orders_with_ties() {
        let mut history = PlayHistory::load(None);
        history.record("a", 10);
        history.record("b", 10);
        history.record("c", 5);
        history.record("c", 6);
        history.record("d", 20);
        assert_eq!(history.recent(), ["d", "a", "b", "c"]);
        assert_eq!(history.most_played(), ["c", "d", "a", "b"]);
    }

    #[test]
    fn revision_grows_and_save_writes_only_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let mut history = PlayHistory::load(Some(file.clone()));
        history.save();
        assert!(!file.exists());
        let before = history.revision();
        history.record("a", 1);
        assert!(history.revision() > before);
    }

    #[test]
    fn clear_forgets_and_empties_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let mut history = PlayHistory::load(Some(file.clone()));
        history.record("a", 1);
        history.save();
        let before = history.revision();
        history.clear();
        assert!(history.is_empty());
        assert!(history.revision() > before);
        assert!(PlayHistory::load(Some(file)).is_empty());
    }

    fn heard(position: u64, length: Option<u64>, playing: bool) -> Option<Heard<'static>> {
        Some(Heard {
            path: "a.flac",
            slot: Some(0),
            position: secs(position),
            length: length.map(secs),
            playing,
        })
    }

    /// Ticks once a second from `from` to `to` seconds, playing; returns how many counted.
    fn play(
        listening: &mut Listening,
        start: Instant,
        from: u64,
        to: u64,
        length: Option<u64>,
    ) -> usize {
        (from..=to)
            .filter(|&t| listening.tick(heard(t, length, true), start + secs(t)))
            .count()
    }

    #[test]
    fn counts_after_30_seconds_once() {
        let start = Instant::now();
        let mut listening = Listening::new();
        assert_eq!(play(&mut listening, start, 0, 29, Some(300)), 0);
        assert!(listening.tick(heard(30, Some(300), true), start + secs(30)));
        assert_eq!(play(&mut listening, start, 31, 200, Some(300)), 0);
    }

    #[test]
    fn short_tracks_count_at_half() {
        let start = Instant::now();
        let mut listening = Listening::new();
        assert_eq!(play(&mut listening, start, 0, 9, Some(20)), 0);
        assert!(listening.tick(heard(10, Some(20), true), start + secs(10)));
    }

    #[test]
    fn unknown_length_counts_at_30_seconds() {
        let start = Instant::now();
        let mut listening = Listening::new();
        assert_eq!(play(&mut listening, start, 0, 29, None), 0);
        assert!(listening.tick(heard(30, None, true), start + secs(30)));
    }

    #[test]
    fn a_pause_keeps_the_time_before_it() {
        let start = Instant::now();
        let mut listening = Listening::new();
        assert_eq!(play(&mut listening, start, 0, 20, Some(300)), 0);
        // An hour paused adds nothing.
        assert!(!listening.tick(heard(20, Some(300), false), start + secs(21)));
        assert!(!listening.tick(heard(20, Some(300), false), start + secs(3600)));
        let resumed = start + secs(3600);
        let counted = (0..=10)
            .filter(|&t| listening.tick(heard(20 + t, Some(300), true), resumed + secs(t)))
            .count();
        assert_eq!(counted, 1);
    }

    #[test]
    fn seeking_forward_is_not_listening() {
        let start = Instant::now();
        let mut listening = Listening::new();
        assert!(!listening.tick(heard(0, Some(300), true), start));
        assert!(!listening.tick(heard(200, Some(300), true), start + secs(1)));
        assert!(!listening.tick(heard(201, Some(300), true), start + secs(2)));
    }

    #[test]
    fn sleep_and_rare_ticks_count_at_most_5_seconds_each() {
        let start = Instant::now();
        let mut listening = Listening::new();
        assert!(!listening.tick(heard(0, Some(300), true), start));
        // The computer slept for hours.
        assert!(!listening.tick(heard(1, Some(300), true), start + secs(36_000)));
        let mut now = start + secs(36_000);
        let mut counted = 0;
        for step in 1..=5 {
            now += secs(4);
            counted += usize::from(listening.tick(heard(1 + step * 4, Some(300), true), now));
        }
        // 5 + 4 * 5 = 25 seconds heard.
        assert_eq!(counted, 0);
        now += secs(5);
        assert!(listening.tick(heard(26, Some(300), true), now));
    }

    #[test]
    fn repeat_one_counts_each_repetition() {
        let start = Instant::now();
        let mut listening = Listening::new();
        let mut counted = 0;
        for round in 0..3u64 {
            let base = start + secs(round * 41);
            counted += (0..=40)
                .filter(|&t| listening.tick(heard(t, Some(40), true), base + secs(t)))
                .count();
        }
        assert_eq!(counted, 3);
    }

    #[test]
    fn a_short_track_that_repeats_counts_each_time() {
        let start = Instant::now();
        let mut listening = Listening::new();
        let millis = Duration::from_millis;
        // Four seconds long, seen once a second.
        let counted = (0..40u64)
            .filter(|&t| {
                let position = millis((t * 1000) % 4000);
                let heard = Heard {
                    position,
                    ..heard(0, Some(4), true).unwrap()
                };
                listening.tick(Some(heard), start + millis(t * 1000))
            })
            .count();
        assert_eq!(counted, 10);
    }

    #[test]
    fn a_change_of_place_in_the_queue_does_not_count_again() {
        let start = Instant::now();
        let mut listening = Listening::new();
        let counted = (0..=100)
            .filter(|&t| {
                let heard = Heard {
                    slot: Some(if t < 40 { 5 } else { 4 }),
                    ..heard(t, Some(300), true).unwrap()
                };
                listening.tick(Some(heard), start + secs(t))
            })
            .count();
        assert_eq!(counted, 1);
    }

    #[test]
    fn a_file_of_a_newer_version_is_shown_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let text = r#"{"version":2,"tracks":{"a.flac":{"count":2,"last":30,"skips":1}},"more":[]}"#;
        fs::write(&file, text).unwrap();
        let mut history = PlayHistory::load(Some(file.clone()));
        assert_eq!(history.play("a.flac"), Some(&Play { count: 2, last: 30 }));
        history.record("a.flac", 40);
        history.save();
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }

    #[test]
    fn another_track_or_slot_is_another_start() {
        let start = Instant::now();
        let mut listening = Listening::new();
        assert_eq!(play(&mut listening, start, 0, 20, Some(300)), 0);
        let other = Heard {
            path: "b.flac",
            slot: Some(1),
            position: secs(0),
            length: Some(secs(300)),
            playing: true,
        };
        // b starts from nothing: 20 seconds of a do not carry over.
        let mut counted = 0;
        for t in 0..=29 {
            let heard = Heard {
                position: secs(t),
                ..other
            };
            counted += usize::from(listening.tick(Some(heard), start + secs(21 + t)));
        }
        assert_eq!(counted, 0);
        assert!(!listening.tick(None, start + secs(60)));
    }
}
