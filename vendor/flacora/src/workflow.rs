//! What happens when an extension fails, so that a download needs nobody to look after it: the
//! next best quality, a wait when the site or the network asks for one, then the next extension
//! that takes the same link. From Flacora 1.0.9, without its settings and saved queue.

use std::time::{Duration, Instant};

use crate::app::App;
use crate::extensions::{self, Kind};
use crate::jobs::{Job, Status};
use crate::services;
use crate::store::Installed;

/// Runs of one download without the user asking again, whatever the extension.
const MOST_RUNS: u32 = 4;
/// Waits for the network or the site before another extension is tried.
const MOST_WAITS: u32 = 2;
/// The first wait; each one after it is twice as long.
const FIRST_WAIT: Duration = Duration::from_secs(5);
/// The wait when a site has had too many requests and does not say for how long.
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);
/// A longer wait than this, and another extension is tried instead.
const LONGEST_WAIT: Duration = Duration::from_secs(120);
/// An extension that has said nothing for so long is stuck.
const STUCK_AFTER: Duration = Duration::from_secs(15 * 60);

/// Why a run failed, as the extension says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// `quality_unavailable`, `rate_limited`, `network`, …; `unknown` when it gave none.
    pub code: String,
    pub message: String,
    /// Seconds the site asks to wait.
    pub retry_after: Option<u64>,
}

impl Failure {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            retry_after: None,
        }
    }

    /// Whether another extension may do better. Not when the user has to do something first.
    fn another_may_do(&self) -> bool {
        !matches!(
            self.code.as_str(),
            "cancelled" | "login_required" | "auth_required" | FOLDER
        )
    }

    /// Whether the connection may be why: the site cannot be reached, or turns it away, as
    /// many do with a VPN. Not when the extension says something else is.
    fn may_be_the_connection(&self) -> bool {
        match self.code.as_str() {
            "network" | "timeout" | "service_unavailable" | "rate_limited" => true,
            "unknown" => {
                let message = self.message.to_lowercase();
                let of_the_track = ["not available", "not found", "no other service"]
                    .iter()
                    .any(|words| message.contains(words));
                message.contains("region")
                    || !(of_the_track || crate::protocol::is_about_quality(&message))
            }
            _ => false,
        }
    }
}

/// The code of a download folder that cannot be used: no extension can help.
pub const FOLDER: &str = "folder";
/// The code of an extension that did not even start.
pub(crate) const NOT_STARTED: &str = "not_started";

/// The runs of a job since the user asked for it.
#[derive(Clone, Debug, Default)]
pub struct Attempts {
    /// The extensions that failed: id and name.
    pub tried: Vec<(String, String)>,
    runs: u32,
    /// Waits of the current extension.
    waits: u32,
    /// Whether the connection may be why it failed, a VPN for instance.
    pub connection: bool,
    /// What the extension said about its failure, until it exits.
    pub failure: Option<Failure>,
    /// When the running extension last said something.
    pub heard_at: Option<Instant>,
    stuck: bool,
    /// The next run does not start before then.
    retry_at: Option<Instant>,
}

impl Attempts {
    pub(crate) fn begin(&mut self, now: Instant) {
        self.runs += 1;
        self.failure = None;
        self.heard_at = Some(now);
        self.stuck = false;
        self.retry_at = None;
    }

    /// Whether the job waits before it is tried again.
    pub fn is_waiting(&self) -> bool {
        self.retry_at.is_some()
    }
}

impl App {
    /// Whether this queued job may start: neither it nor its extension has to wait.
    pub(crate) fn may_start(&self, job: &Job, now: Instant) -> bool {
        job.attempts.retry_at.is_none_or(|at| at <= now)
            && !self.is_cooling(&job.extension.manifest.id, now)
    }

    pub(crate) fn is_cooling(&self, id: &str, now: Instant) -> bool {
        self.cooling.get(id).is_some_and(|until| *until > now)
    }

    /// Goes on with a job that has just failed, when something else can still be tried: it is
    /// queued again then. Otherwise it stays failed and says what was tried.
    pub(crate) fn recover(&mut self, index: usize, now: Instant) {
        let Some(job) = self.jobs.get_mut(index) else {
            return;
        };
        let Status::Failed(message) = &job.status else {
            return;
        };
        let mut failure = job
            .attempts
            .failure
            .take()
            .unwrap_or_else(|| Failure::new("unknown", message.clone()));
        if std::mem::take(&mut job.attempts.stuck) {
            failure = Failure::new("timeout", "The extension stopped answering");
            job.status = Status::Failed(failure.message.clone());
        }
        job.attempts.connection |= failure.may_be_the_connection();
        let kind = job.extension.manifest.kind;
        if kind.is_lookup() || job.try_lower_quality(&failure) {
            return;
        }
        let id = job.extension.manifest.id.clone();
        let name = job.extension.manifest.name.clone();
        let may_run = job.attempts.runs < MOST_RUNS;
        let may_wait = may_run && job.attempts.waits < MOST_WAITS;
        let wait = match failure.code.as_str() {
            "rate_limited" => {
                let wait = failure
                    .retry_after
                    .map_or(RATE_LIMIT_WAIT, Duration::from_secs)
                    .clamp(FIRST_WAIT, Duration::from_secs(24 * 60 * 60));
                // For every job of this extension, not only this one.
                self.cooling.insert(id.clone(), now + wait);
                if wait > LONGEST_WAIT {
                    self.leave_extension(&id, wait, now);
                }
                (wait <= LONGEST_WAIT).then_some(wait)
            }
            "network" => Some(FIRST_WAIT * 2_u32.pow(job.attempts.waits)),
            _ => None,
        };
        if let Some(wait) = wait
            && may_wait
        {
            self.wait_and_retry(index, now + wait, &failure);
            return;
        }
        let Some(job) = self.jobs.get_mut(index) else {
            return;
        };
        if !job.attempts.tried.iter().any(|(tried, _)| *tried == id) {
            job.attempts.tried.push((id, name));
        }
        if may_run
            && failure.another_may_do()
            && let Some(next) = self.next_extension(index, now)
        {
            self.switch_extension(index, next, &failure);
            return;
        }
        if may_wait && failure.code == "service_unavailable" {
            self.wait_and_retry(index, now + FIRST_WAIT, &failure);
            return;
        }
        let Some(job) = self.jobs.get_mut(index) else {
            return;
        };
        if job.attempts.tried.len() > 1 {
            let names: Vec<&str> = job
                .attempts
                .tried
                .iter()
                .map(|(_, name)| name.as_str())
                .collect();
            job.status = Status::Failed(format!(
                "{} (tried {})",
                failure.message.trim_end_matches('.'),
                names.join(", ")
            ));
        }
    }

    /// Gives the queued jobs of an extension whose site asks for a long wait to another one; a
    /// job that no other extension takes fails and says why, rather than wait for hours.
    fn leave_extension(&mut self, id: &str, wait: Duration, now: Instant) {
        let minutes = wait.as_secs().div_ceil(60);
        for index in 0..self.jobs.len() {
            let Some(job) = self.jobs.get(index) else {
                return;
            };
            if job.status != Status::Queued || job.extension.manifest.id != id {
                continue;
            }
            let failure = Failure::new(
                "rate_limited",
                format!(
                    "{} asks to wait {minutes} minutes",
                    job.extension.manifest.name
                ),
            );
            if let Some(next) = self.next_extension(index, now) {
                self.switch_extension(index, next, &failure);
            } else if let Some(job) = self.jobs.get_mut(index) {
                job.attempts.connection = true;
                job.status = Status::Failed(failure.message);
            }
        }
    }

    /// Makes way for a job the user asks for again: another extension when its own has to
    /// wait, or that one after all when there is no other.
    pub(crate) fn make_way(&mut self, index: usize, now: Instant) {
        let Some(job) = self.jobs.get(index) else {
            return;
        };
        let id = job.extension.manifest.id.clone();
        if !self.is_cooling(&id, now) {
            return;
        }
        if let Some(next) = self.next_extension(index, now) {
            let failure = Failure::new("rate_limited", "Its site asks to wait");
            self.switch_extension(index, next, &failure);
        } else {
            self.cooling.remove(&id);
        }
    }

    /// Whether a queued job waits for the network or a site, not for its turn.
    pub fn is_waiting(&self, job: &Job) -> bool {
        job.status == Status::Queued
            && (job.attempts.is_waiting()
                || self.is_cooling(&job.extension.manifest.id, Instant::now()))
    }

    fn wait_and_retry(&mut self, index: usize, at: Instant, failure: &Failure) {
        if let Some(job) = self.jobs.get_mut(index) {
            job.log
                .push(format!("{}: trying again in a moment", failure.message));
            job.attempts.waits += 1;
            job.attempts.retry_at = Some(at);
            job.queue_again();
        }
    }

    /// The best extension for the job's link that has not failed on it, is not known to be
    /// down and does not have to wait.
    fn next_extension(&self, index: usize, now: Instant) -> Option<Installed> {
        let job = self.jobs.get(index)?;
        let host = extensions::url_host(&job.url)?;
        let found = match job.extension.manifest.kind {
            Kind::Downloader => self.candidates_for(&host),
            Kind::Resolver => self.resolvers_for(&host),
            _ => return None,
        };
        found
            .into_iter()
            .find(|item| {
                let id = &item.manifest.id;
                !job.attempts.tried.iter().any(|(tried, _)| tried == id)
                    && !self.is_cooling(id, now)
                    && !self.is_offline(id)
            })
            .cloned()
    }

    fn switch_extension(&mut self, index: usize, next: Installed, failure: &Failure) {
        let picks = next
            .manifest
            .options
            .iter()
            .map(|option| self.pick_index(&next.manifest.id, option))
            .collect();
        if let Some(job) = self.jobs.get_mut(index) {
            job.log.push(format!(
                "{} failed: {}. Trying {}.",
                job.extension.manifest.name, failure.message, next.manifest.name
            ));
            job.attempts.waits = 0;
            job.picks = picks;
            job.extension = next;
            job.queue_again();
        }
    }

    /// Stops the extensions that are stuck and starts the jobs whose wait is over. Answers how
    /// long until there is something to do again.
    pub fn watch_jobs(&mut self, now: Instant) -> Option<Duration> {
        let cooling = self.cooling.len();
        self.cooling.retain(|_, until| *until > now);
        let mut due = self.cooling.len() < cooling;
        let mut next: Option<Duration> = None;
        let mut later = |at: Instant| {
            let wait = at.saturating_duration_since(now);
            next = Some(next.map_or(wait, |next| next.min(wait)));
        };
        for job in &mut self.jobs {
            match job.status {
                Status::Running => {
                    // No handle: the extension is done and its files are being put away.
                    let (Some(handle), Some(heard)) = (&job.handle, job.attempts.heard_at) else {
                        continue;
                    };
                    if job.cancelling || job.attempts.stuck {
                        continue;
                    }
                    if now.saturating_duration_since(heard) >= STUCK_AFTER {
                        job.attempts.stuck = true;
                        handle.cancel();
                    } else {
                        later(heard + STUCK_AFTER);
                    }
                }
                Status::Queued => {
                    if let Some(at) = job.attempts.retry_at {
                        if at <= now {
                            job.attempts.retry_at = None;
                            due = true;
                        } else {
                            later(at);
                        }
                    }
                    if let Some(until) = self.cooling.get(&job.extension.manifest.id) {
                        later(*until);
                    }
                }
                _ => {}
            }
        }
        if due {
            self.pump();
        }
        next
    }

    /// Whether a download failed for good and the connection may be why.
    pub fn connection_may_be_why(&self) -> bool {
        self.jobs
            .iter()
            .any(|job| matches!(job.status, Status::Failed(_)) && job.attempts.connection)
    }

    /// Whether this track is already queued, running or waiting for a choice.
    pub fn is_already_queued(&self, url: &str) -> bool {
        let key = same_track(url);
        self.jobs.iter().any(|job| {
            job.lookup_file.is_none()
                && !job.is_finished()
                && (same_track(&job.original_url) == key || same_track(&job.url) == key)
        })
    }
}

/// One text for all the links of a track: without what the site adds to follow who shares it.
fn same_track(link: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(link.trim()) else {
        return link.trim().to_owned();
    };
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    let query = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    let parts: Vec<&str> = url
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect();
    let service = services::detect(&host).map_or("", |service| service.key);
    let track = match service {
        "apple" => query("i"),
        "amazon" => match parts.as_slice() {
            ["tracks", id] => Some((*id).to_owned()),
            _ => query("trackAsin"),
        },
        "spotify" | "tidal" | "deezer" | "qobuz" => parts
            .iter()
            .position(|part| *part == "track")
            .and_then(|place| parts.get(place + 1))
            .map(|id| (*id).to_owned())
            .or_else(|| {
                let id = url.fragment()?;
                (service == "qobuz" && id.bytes().all(|byte| byte.is_ascii_digit()))
                    .then(|| id.to_owned())
            }),
        _ => None,
    };
    if let Some(track) = track.filter(|track| !track.is_empty()) {
        // Amazon's numbers belong to a country's shop.
        let shop = if service == "amazon" {
            host.as_str()
        } else {
            ""
        };
        return format!("{service}:{shop}:{track}");
    }
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(key, _)| {
            !key.starts_with("utm_") && !matches!(key.as_ref(), "si" | "ref" | "ref_")
        })
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    url.set_query(None);
    if !kept.is_empty() {
        url.query_pairs_mut().extend_pairs(kept);
    }
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::same_track;

    #[test]
    fn links_to_one_track_are_the_same_and_tracks_of_one_album_are_not() {
        for (one, other) in [
            (
                "https://open.spotify.com/intl-fr/track/abc?si=x",
                "https://open.spotify.com/track/abc",
            ),
            (
                "https://www.tidal.com/browse/track/123",
                "https://tidal.com/track/123?utm_source=x",
            ),
            (
                "https://www.qobuz.com/us-en/album/a/b#123",
                "https://open.qobuz.com/track/123",
            ),
            (
                "https://music.amazon.com/albums/A?trackAsin=B",
                "https://music.amazon.com/tracks/B",
            ),
        ] {
            assert_eq!(same_track(one), same_track(other));
        }
        for (one, other) in [
            (
                "https://music.apple.com/us/album/a/1?i=2",
                "https://music.apple.com/us/album/a/1?i=3",
            ),
            (
                "https://music.amazon.com/albums/A?trackAsin=B",
                "https://music.amazon.com/albums/A?trackAsin=C",
            ),
        ] {
            assert_ne!(same_track(one), same_track(other));
        }
    }
}
