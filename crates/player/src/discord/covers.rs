//! The web address of each album's cover for Discord, remembered in the cache folder so that
//! each album is asked about once: the Cover Art Archive's address (and how it was found), or
//! "none" (which is asked again after 3 days). A question that got no answer is asked again
//! soon, then less and less often.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use rustmusic_core::online::{CoverAddress, FoundBy};

use crate::settings::write_atomically;

/// Name of the file, in the cache folder.
pub const FILE: &str = "discord-covers.json";
/// How long "this album has no cover" is believed (new albums often get their cover in the
/// archive some days after they come out).
pub const NONE_EXPIRES: u64 = 3 * 24 * 60 * 60;
/// How long to wait before asking again about an album whose last `failures` questions got no
/// answer (the services could not be reached): 10 seconds, 30 seconds, a minute, then every 5
/// minutes.
pub fn retry_after(failures: u32) -> Duration {
    Duration::from_secs(match failures {
        0 | 1 => 10,
        2 => 30,
        3 => 60,
        _ => 5 * 60,
    })
}
/// Most albums remembered.
const MAX_ENTRIES: usize = 10_000;
/// The rules the answers were found with: 2 (every matching release group, then the
/// recording's), 3 (the archive's redirect is believed without following it;
/// before, a missing picture behind the redirect could be taken for "none"). A "none" found
/// with older rules is asked again.
const RULES: u32 = 3;

/// What is known about one album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Known {
    Address(String),
    None,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    /// The address, or `None` when the album has no cover there.
    address: Option<String>,
    /// When it was learnt (Unix time in seconds).
    checked: u64,
    /// The rules it was found with (missing in the oldest files: 1).
    #[serde(default = "first_rules")]
    rules: u32,
    /// How the address was found: `album` or `recording`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    found_by: Option<String>,
}

fn first_rules() -> u32 {
    1
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    albums: HashMap<String, Entry>,
}

/// The remembered addresses, and the questions waiting for an answer.
#[derive(Debug, Default)]
pub struct CoverAddresses {
    file: Option<PathBuf>,
    albums: HashMap<String, Entry>,
    /// The questions that got no answer: when the last one ended, and how many in a row.
    failed: HashMap<String, (Instant, u32)>,
    /// The questions whose answer is still expected.
    waiting: HashSet<String>,
}

/// The key of an album.
pub fn key(artist: &str, album: &str) -> String {
    format!(
        "{}\u{1f}{}",
        artist.trim().to_lowercase(),
        album.trim().to_lowercase()
    )
}

/// The key of a track without an album (its cover is looked up through the recording).
pub fn track_key(artist: &str, title: &str) -> String {
    format!(
        "{}\u{1f}track\u{1f}{}",
        artist.trim().to_lowercase(),
        title.trim().to_lowercase()
    )
}

impl CoverAddresses {
    /// Reads `file` (nothing is kept without one). A missing or damaged file starts empty.
    pub fn load(file: Option<PathBuf>) -> Self {
        let albums = file
            .as_deref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
            .map(|saved| saved.albums)
            .unwrap_or_default();
        Self {
            file,
            albums,
            failed: HashMap::new(),
            waiting: HashSet::new(),
        }
    }

    /// What is known about the album `key` at `now` (Unix time in seconds). A "none" found with
    /// older rules counts as unknown.
    pub fn get(&self, key: &str, now: u64) -> Known {
        match self.albums.get(key) {
            Some(Entry {
                address: Some(address),
                ..
            }) => Known::Address(address.clone()),
            Some(Entry {
                address: None,
                checked,
                rules,
                ..
            }) if *rules >= RULES && now.saturating_sub(*checked) < NONE_EXPIRES => Known::None,
            _ => Known::Unknown,
        }
    }

    /// Whether to ask about the album `key` now: not while an earlier question waits for its
    /// answer, nor, after questions that got none, before [`retry_after`] has passed. Asking
    /// makes it wait for its answer.
    pub fn should_ask(&mut self, key: &str, now: Instant) -> bool {
        if self.waiting.contains(key) {
            return false;
        }
        if let Some((ended, failures)) = self.failed.get(key)
            && now.saturating_duration_since(*ended) < retry_after(*failures)
        {
            return false;
        }
        self.waiting.insert(key.to_owned());
        true
    }

    /// Whether the answer about `key` is still expected.
    pub fn is_waiting(&self, key: &str) -> bool {
        self.waiting.contains(key)
    }

    /// The question about `key` was dropped before it was asked: it may be asked again later.
    pub fn forget(&mut self, key: &str) {
        self.waiting.remove(key);
    }

    /// The answer about `key`, received at `now` (Unix time in seconds) and `at`: `Ok` is
    /// remembered (and saved); `Err` (no answer) is not, and counts towards waiting longer
    /// before the next question.
    pub fn record(
        &mut self,
        key: &str,
        answer: Result<Option<CoverAddress>, ()>,
        now: u64,
        at: Instant,
    ) {
        self.waiting.remove(key);
        let Ok(found) = answer else {
            let failures = self.failed.get(key).map_or(0, |(_, failures)| *failures);
            self.failed
                .insert(key.to_owned(), (at, failures.saturating_add(1)));
            return;
        };
        self.failed.remove(key);
        if self.albums.len() >= MAX_ENTRIES && !self.albums.contains_key(key) {
            // The oldest answers go first.
            let mut by_age: Vec<(u64, String)> = self
                .albums
                .iter()
                .map(|(key, entry)| (entry.checked, key.clone()))
                .collect();
            by_age.sort_unstable();
            for (_, old) in by_age.into_iter().take(MAX_ENTRIES / 10) {
                self.albums.remove(&old);
            }
        }
        let found_by = found.as_ref().map(|found| {
            match found.found_by {
                FoundBy::Album => "album",
                FoundBy::Recording => "recording",
            }
            .to_owned()
        });
        self.albums.insert(
            key.to_owned(),
            Entry {
                address: found.map(|found| found.url),
                checked: now,
                rules: RULES,
                found_by,
            },
        );
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.file else {
            return;
        };
        let saved = Saved {
            albums: self.albums.clone(),
        };
        match serde_json::to_vec(&saved) {
            Ok(bytes) => {
                if let Err(error) = write_atomically(path, &bytes) {
                    log::debug!("cannot save {}: {error}", path.display());
                }
            }
            Err(error) => log::debug!("cannot write the Discord covers: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn found(url: &str) -> CoverAddress {
        CoverAddress {
            url: url.to_owned(),
            found_by: FoundBy::Album,
        }
    }

    #[test]
    fn answers_are_remembered_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let mut covers = CoverAddresses::load(Some(file.clone()));
        let album = key(" Aurora Fields", "Northern LIGHTS ");
        assert_eq!(album, key("aurora fields", "northern lights"));
        assert_eq!(covers.get(&album, NOW), Known::Unknown);
        covers.record(
            &album,
            Ok(Some(found("https://x/front-500"))),
            NOW,
            Instant::now(),
        );
        assert_eq!(
            covers.get(&album, NOW),
            Known::Address("https://x/front-500".to_owned())
        );
        let other = key("Lena Marlowe", "Paper Boats");
        covers.record(&other, Ok(None), NOW, Instant::now());
        assert_eq!(covers.get(&other, NOW), Known::None);

        // Read back at the next start.
        let again = CoverAddresses::load(Some(file));
        assert_eq!(
            again.get(&album, NOW + 400 * 86_400),
            Known::Address("https://x/front-500".to_owned()),
            "an address does not expire"
        );
        assert_eq!(again.get(&other, NOW + 2 * 86_400), Known::None);
        assert_eq!(
            again.get(&other, NOW + 3 * 86_400 + 1),
            Known::Unknown,
            "\"none\" expires after 3 days"
        );
    }

    #[test]
    fn a_question_is_asked_once_and_no_answer_is_not_remembered() {
        let mut covers = CoverAddresses::load(None);
        let album = key("A", "B");
        let t = Instant::now();
        assert!(covers.should_ask(&album, t));
        assert!(!covers.should_ask(&album, t + Duration::from_secs(5)));
        covers.record(&album, Err(()), NOW, t + Duration::from_secs(5));
        assert_eq!(covers.get(&album, NOW), Known::Unknown);
        assert!(!covers.should_ask(&album, t + Duration::from_secs(14)));
        assert!(covers.should_ask(&album, t + Duration::from_secs(15)));
    }

    #[test]
    fn questions_without_answers_are_asked_again_sooner_then_later() {
        let mut covers = CoverAddresses::load(None);
        let album = key("Neon Bloom", "Electric Garden");
        let mut t = Instant::now();
        assert!(covers.should_ask(&album, t));
        // No answer each time: 10 s, 30 s, 60 s, then 5 minutes, and 5 minutes again.
        for wait in [10, 30, 60, 300, 300] {
            covers.record(&album, Err(()), NOW, t);
            assert!(
                !covers.should_ask(&album, t + Duration::from_secs(wait - 1)),
                "{wait}"
            );
            t += Duration::from_secs(wait);
            assert!(covers.should_ask(&album, t), "{wait}");
        }
        // An answer resets the count: after the next failure, 10 seconds again.
        covers.record(&album, Ok(None), NOW, t);
        assert_eq!(covers.get(&album, NOW), Known::None);
        let other = key("Neon Bloom", "Static Petals");
        assert!(covers.should_ask(&other, t));
        covers.record(&other, Err(()), NOW, t);
        covers.record(&other, Err(()), NOW, t);
        assert!(!covers.should_ask(&other, t + Duration::from_secs(29)));
        assert!(covers.should_ask(&other, t + Duration::from_secs(30)));
        covers.record(&other, Ok(None), NOW, t + Duration::from_secs(31));
        assert!(covers.should_ask(&other, t + Duration::from_secs(31)));
        covers.record(&other, Err(()), NOW, t + Duration::from_secs(32));
        assert!(!covers.should_ask(&other, t + Duration::from_secs(41)));
        assert!(covers.should_ask(&other, t + Duration::from_secs(42)));
    }

    #[test]
    fn a_damaged_file_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        std::fs::write(&file, b"{ not json").unwrap();
        let covers = CoverAddresses::load(Some(file));
        assert_eq!(covers.get(&key("A", "B"), NOW), Known::Unknown);
    }

    #[test]
    fn a_none_of_5_4_0_is_asked_again_and_the_source_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let album = key("Sunset Drive", "Golden Hour");
        let found_earlier = key("Aurora Fields", "Northern Lights");
        // The file in its oldest form: no rules, no source.
        std::fs::write(
            &file,
            format!(
                r#"{{"albums": {{"{}": {{"address": null, "checked": {NOW}}},
                   "{}": {{"address": "https://x/front-500", "checked": {NOW}}}}}}}"#,
                album.replace('\u{1f}', "\\u001f"),
                found_earlier.replace('\u{1f}', "\\u001f")
            ),
        )
        .unwrap();
        let mut covers = CoverAddresses::load(Some(file.clone()));
        assert_eq!(covers.get(&album, NOW), Known::Unknown, "asked again");
        assert_eq!(
            covers.get(&found_earlier, NOW),
            Known::Address("https://x/front-500".to_owned()),
            "an address found earlier stays"
        );
        covers.record(
            &album,
            Ok(Some(CoverAddress {
                url: "https://y/front-500".to_owned(),
                found_by: FoundBy::Recording,
            })),
            NOW,
            Instant::now(),
        );
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains(r#""found_by":"recording""#), "{saved}");
        assert!(saved.contains(r#""rules":3"#), "{saved}");
        // A "none" found with the new rules is believed.
        let other = key("Lena Marlowe", "Paper Boats");
        covers.record(&other, Ok(None), NOW, Instant::now());
        assert_eq!(
            CoverAddresses::load(Some(file)).get(&other, NOW),
            Known::None
        );
    }

    #[test]
    fn a_question_waits_for_its_answer_and_a_dropped_one_may_be_asked_again() {
        let mut covers = CoverAddresses::load(None);
        let album = key("A", "B");
        let t = Instant::now();
        assert!(!covers.is_waiting(&album));
        assert!(covers.should_ask(&album, t));
        assert!(covers.is_waiting(&album));
        covers.forget(&album);
        assert!(!covers.is_waiting(&album));
        assert!(covers.should_ask(&album, t + Duration::from_secs(1)));
        covers.record(&album, Err(()), NOW, Instant::now());
        assert!(!covers.is_waiting(&album), "no answer is coming");
    }
}
