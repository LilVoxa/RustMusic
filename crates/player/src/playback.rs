//! Playback control: the [`Queue`] driving an [`AudioOutput`].
//!
//! [`Playback`] decides what to start, when to move on and what to tell the listener; the
//! output only plays one file at a time. Tests drive it with a fake output.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustmusic_core::models::Track;

use crate::formats;
use crate::queue::{Advance, Queue, RepeatMode, Rng};

/// Below this position, "previous" goes to the previous track; from it on, it restarts the
/// current one.
pub const RESTART_THRESHOLD: Duration = Duration::from_secs(3);

/// Something the output reports on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputEvent {
    /// The file that was started played to its end.
    Finished,
    /// The file that was started cannot be decoded.
    Failed(String),
}

/// Where sound goes. One file plays at a time; starting another replaces it.
pub trait AudioOutput {
    /// Whether sound can be played at all (false when the computer has no audio device).
    fn is_available(&self) -> bool;
    /// Starts playing the file from its beginning, replacing what was playing.
    fn start(&mut self, path: &Path);
    fn pause(&mut self);
    fn resume(&mut self);
    /// Stops and forgets the current file.
    fn stop(&mut self);
    fn seek(&mut self, position: Duration);
    /// Sets the volume, from 0 (silent) to 1 (full).
    fn set_volume(&mut self, volume: f32);
    /// The position in the current file.
    fn position(&self) -> Duration;
    /// The next event about the file that was started last, if any.
    fn poll_event(&mut self) -> Option<OutputEvent>;
    /// Tries to open the sound device again (after none was found). The default does nothing.
    fn reconnect(&mut self) {}
}

/// The notice shown when every track of the queue failed in a row.
pub const NOTHING_PLAYABLE: &str = "None of the tracks in the queue could be played. The files may \
    be missing (for example on a drive that is not connected) or damaged.";

/// Whether something is playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Stopped,
    Playing,
    Paused,
}

/// The queue, the output and the playback state.
pub struct Playback {
    output: Box<dyn AudioOutput>,
    queue: Queue<Arc<Track>>,
    status: Status,
    volume: f32,
    muted: bool,
    notices: Vec<String>,
    told_no_device: bool,
    /// Tracks that failed (could not be opened, decoded or played) since one last worked.
    failed_in_a_row: usize,
    /// Something was to be started when no device was found; it starts when one appears.
    waiting_for_device: bool,
    /// A queue restored at start is paused before its current track was ever started: the
    /// position to start it from when the listener presses play.
    resume_at: Option<Duration>,
}

impl Playback {
    pub fn new(output: Box<dyn AudioOutput>, rng: Rng) -> Self {
        let mut playback = Self {
            output,
            queue: Queue::new(rng),
            status: Status::Stopped,
            volume: 0.8,
            muted: false,
            notices: Vec::new(),
            told_no_device: false,
            failed_in_a_row: 0,
            waiting_for_device: false,
            resume_at: None,
        };
        playback.apply_volume();
        playback
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn is_playing(&self) -> bool {
        self.status == Status::Playing
    }

    /// Whether the output can play sound.
    pub fn has_output(&self) -> bool {
        self.output.is_available()
    }

    pub fn queue(&self) -> &Queue<Arc<Track>> {
        &self.queue
    }

    /// Shows the tracks of the queue as they are in a library read since, by path.
    pub fn refresh_tracks(&mut self, find: impl Fn(&str) -> Option<Arc<Track>>) {
        self.queue.refresh(|track| find(&track.path));
    }

    /// The current track, playing, paused or stopped.
    pub fn current(&self) -> Option<&Arc<Track>> {
        self.queue.current()
    }

    /// The position in the current track (zero when stopped).
    pub fn position(&self) -> Duration {
        if let Some(position) = self.resume_at {
            position
        } else if self.status == Status::Stopped {
            Duration::ZERO
        } else {
            self.output.position()
        }
    }

    /// The length of the current track, when its file says.
    pub fn duration(&self) -> Option<Duration> {
        self.current()
            .and_then(|track| track.duration_ms)
            .map(Duration::from_millis)
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn shuffle(&self) -> bool {
        self.queue.shuffle()
    }

    pub fn repeat(&self) -> RepeatMode {
        self.queue.repeat()
    }

    /// Short messages for the listener, such as a skipped file; taken once.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// Plays `tracks` from the one at `start`, and queues the rest of them.
    pub fn play_list(&mut self, tracks: Vec<Arc<Track>>, start: usize) {
        self.queue.set_items(tracks, start);
        self.start_fresh();
    }

    /// Puts back a queue saved at the end of the last run, paused: the current track starts
    /// at `elapsed` when the listener presses play. Nothing is started now. With no current
    /// item, playback is stopped and play starts the first upcoming track.
    pub fn restore(
        &mut self,
        tracks: Vec<Arc<Track>>,
        order: Vec<usize>,
        position: Option<usize>,
        elapsed: Duration,
    ) {
        self.queue.restore(tracks, order, position);
        self.waiting_for_device = false;
        if self.queue.current().is_some() {
            let limit = self.duration().unwrap_or(Duration::MAX);
            self.resume_at = Some(elapsed.min(limit));
            self.status = Status::Paused;
        } else {
            self.resume_at = None;
            self.status = Status::Stopped;
        }
    }

    /// Removes the upcoming track `offset` places after the current one; it never interrupts
    /// the current track.
    pub fn remove_upcoming(&mut self, offset: usize) -> Option<Arc<Track>> {
        self.queue.remove_upcoming(offset)
    }

    /// Removes every track after the current one.
    pub fn clear_upcoming(&mut self) {
        self.queue.clear_upcoming();
    }

    /// Moves an upcoming track from `from` to `to` (places after the current one).
    pub fn move_upcoming(&mut self, from: usize, to: usize) {
        self.queue.move_upcoming(from, to);
    }

    /// Moves an upcoming track to the top of the queue, so that it plays next.
    pub fn play_upcoming_next(&mut self, offset: usize) {
        self.queue.move_upcoming(offset, 0);
    }

    /// Queues `track` to play right after the current one. With an empty queue, it plays now.
    pub fn play_next(&mut self, track: Arc<Track>) {
        if self.queue.is_empty() {
            self.play_list(vec![track], 0);
        } else {
            self.queue.insert_next(track);
        }
    }

    /// Queues `track` after everything else. With an empty queue, it plays now.
    pub fn add_to_queue(&mut self, track: Arc<Track>) {
        if self.queue.is_empty() {
            self.play_list(vec![track], 0);
        } else {
            self.queue.push_back(track);
        }
    }

    /// Play when paused or stopped, pause when playing.
    pub fn toggle(&mut self) {
        match self.status {
            Status::Playing => {
                self.output.pause();
                self.status = Status::Paused;
            }
            Status::Paused if self.resume_at.is_some() => self.start_restored(),
            Status::Paused => {
                self.output.resume();
                self.status = Status::Playing;
            }
            Status::Stopped => {
                if self.queue.current().is_none() {
                    // A restored queue whose current track is gone: start the first one.
                    self.queue.advance(Advance::Skip);
                }
                self.start_fresh();
            }
        }
    }

    /// Plays (or resumes); nothing happens when already playing.
    pub fn play(&mut self) {
        if self.status != Status::Playing {
            self.toggle();
        }
    }

    /// Pauses; nothing happens unless playing.
    pub fn pause(&mut self) {
        if self.status == Status::Playing {
            self.toggle();
        }
    }

    /// Starts the current track of a restored queue where it stopped last time.
    fn start_restored(&mut self) {
        let position = self.resume_at.take().unwrap_or_default();
        let item = self.queue.current_list_index();
        self.start_fresh();
        // Only the same track continues where it was; one skipped to starts from its start.
        if self.status == Status::Playing
            && self.queue.current_list_index() == item
            && position > Duration::ZERO
        {
            self.output.seek(position);
        }
    }

    /// Stops playback; the queue is kept.
    pub fn stop(&mut self) {
        self.output.stop();
        self.status = Status::Stopped;
        self.waiting_for_device = false;
        self.resume_at = None;
    }

    /// Goes to the next track (or stops at the end with repeat off).
    pub fn next(&mut self) {
        if self.queue.advance(Advance::Skip).is_some() {
            self.start_fresh();
        } else {
            self.stop();
        }
    }

    /// Restarts the current track when it has played for a few seconds, otherwise goes to the
    /// previous one.
    pub fn previous(&mut self) {
        if let Some(position) = self.resume_at
            && position >= RESTART_THRESHOLD
        {
            self.resume_at = Some(Duration::ZERO);
            return;
        }
        if self.resume_at.is_none()
            && self.status != Status::Stopped
            && self.output.position() >= RESTART_THRESHOLD
        {
            self.output.seek(Duration::ZERO);
            return;
        }
        if self.queue.previous().is_some() {
            self.start_fresh();
        }
    }

    /// Plays the upcoming track `offset` places after the current one.
    pub fn jump_ahead(&mut self, offset: usize) {
        if self.queue.jump_ahead(offset).is_some() {
            self.start_fresh();
        }
    }

    pub fn seek(&mut self, position: Duration) {
        if self.resume_at.is_some() {
            self.resume_at = Some(position);
        } else if self.status != Status::Stopped {
            self.output.seek(position);
        }
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            self.volume
        };
        self.apply_volume();
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.apply_volume();
    }

    pub fn set_shuffle(&mut self, shuffle: bool) {
        self.queue.set_shuffle(shuffle);
    }

    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        self.queue.set_repeat(repeat);
    }

    /// Reacts to what the output reports: moves on at the end of a track, skips a file that
    /// cannot be decoded. Call it regularly (every frame).
    pub fn tick(&mut self) {
        if self.waiting_for_device && self.output.is_available() {
            self.waiting_for_device = false;
            self.start_fresh();
        }
        // A restored queue waits for play without a file started: nothing to check yet.
        if self.resume_at.is_some() {
            return;
        }
        if self.status != Status::Stopped && !self.output.is_available() {
            // The device could not be opened after all.
            self.status = Status::Stopped;
            self.no_device();
        }
        // A bounded loop: each event is handled once, and a file that fails at once cannot
        // keep this loop going for more than the length of the queue.
        for _ in 0..=self.queue.len() {
            let Some(event) = self.output.poll_event() else {
                return;
            };
            if self.status == Status::Stopped {
                continue;
            }
            match event {
                OutputEvent::Finished => {
                    self.failed_in_a_row = 0;
                    if self.queue.advance(Advance::Ended).is_some() {
                        self.start_current();
                    } else {
                        self.stop();
                    }
                }
                OutputEvent::Failed(reason) => {
                    let title = self.current().map(|track| track.title.clone());
                    log::warn!("cannot decode {title:?}: {reason}");
                    let notice = format!(
                        "Skipped “{}”: the file could not be opened or decoded.",
                        title.unwrap_or_default()
                    );
                    if self.count_failure(notice) {
                        self.stop();
                    } else {
                        self.skip_forward();
                    }
                }
            }
        }
    }

    /// Starts the current track, skipping forward over tracks whose format can never be
    /// played. Stops when no track of the queue can be played.
    fn start_current(&mut self) {
        if !self.output.is_available() {
            self.status = Status::Stopped;
            self.no_device();
            return;
        }
        if self.queue.is_empty() {
            self.status = Status::Stopped;
            return;
        }
        for _ in 0..self.queue.len() {
            let Some(track) = self.queue.current() else {
                break;
            };
            if formats::is_playable(&track.format) {
                let path = Path::new(&track.path).to_path_buf();
                self.output.start(&path);
                self.apply_volume();
                self.status = Status::Playing;
                return;
            }
            let notice = format!(
                "Skipped “{}”: {}",
                track.title,
                formats::unplayable_hint(&track.format)
            );
            if self.count_failure(notice) {
                break;
            }
            if self.queue.advance(Advance::Skip).is_none() {
                break;
            }
        }
        self.stop();
    }

    /// Starts the current track on the listener's request: earlier failures are forgotten.
    fn start_fresh(&mut self) {
        self.failed_in_a_row = 0;
        self.resume_at = None;
        self.start_current();
    }

    /// Counts a track that failed. Only the first failure of a series is told (with `notice`);
    /// returns true, after telling it once, when every track of the queue has failed in a row,
    /// so that playback stops instead of going round the queue for ever.
    fn count_failure(&mut self, notice: String) -> bool {
        self.failed_in_a_row += 1;
        if self.failed_in_a_row == 1 {
            self.notices.push(notice);
        }
        if self.failed_in_a_row >= self.queue.len().max(1) {
            self.notices.push(NOTHING_PLAYABLE.to_owned());
            self.failed_in_a_row = 0;
            return true;
        }
        false
    }

    /// No device: tell it once, ask the output to look again, and start when one appears.
    fn no_device(&mut self) {
        if !self.told_no_device {
            self.notices
                .push("No audio device was found, so nothing can be played.".to_owned());
            self.told_no_device = true;
        }
        self.waiting_for_device = !self.queue.is_empty();
        self.output.reconnect();
    }

    /// Moves past a track that failed, without repeating it.
    fn skip_forward(&mut self) {
        if self.queue.advance(Advance::Skip).is_some() {
            self.start_current();
        } else {
            self.stop();
        }
    }

    fn apply_volume(&mut self) {
        let level = if self.muted {
            0.0
        } else {
            // A square curve sounds more even than a straight one.
            self.volume * self.volume
        };
        self.output.set_volume(level);
    }

    /// Stops playback for good (the window is closing).
    pub fn shutdown(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use rustmusic_core::library::{FileInfo, track_from};

    use crate::testing::{FakeLog, FakeOutput};

    fn track(name: &str, format: &str) -> Arc<Track> {
        let info = FileInfo {
            title: Some(name.to_uppercase()),
            duration_ms: Some(180_000),
            ..FileInfo::default()
        };
        Arc::new(track_from(
            Path::new(&format!("/m/{name}.{format}")),
            1,
            &info,
        ))
    }

    fn tracks(names: &[&str]) -> Vec<Arc<Track>> {
        names.iter().map(|name| track(name, "mp3")).collect()
    }

    fn playback() -> (Playback, Arc<Mutex<FakeLog>>) {
        let (output, log) = FakeOutput::with_log();
        (Playback::new(Box::new(output), Rng::new(5)), log)
    }

    fn calls(log: &Arc<Mutex<FakeLog>>) -> Vec<String> {
        std::mem::take(&mut log.lock().unwrap().calls)
    }

    fn push_event(log: &Arc<Mutex<FakeLog>>, event: OutputEvent) {
        log.lock().unwrap().events.push(event);
    }

    #[test]
    fn playing_a_list_starts_the_chosen_track_and_queues_the_rest() {
        let (mut playback, log) = playback();
        playback.play_list(tracks(&["a", "b", "c"]), 1);
        assert_eq!(calls(&log), ["start b.mp3"]);
        assert_eq!(playback.status(), Status::Playing);
        assert_eq!(playback.current().unwrap().title, "B");
        let upcoming: Vec<_> = playback
            .queue()
            .upcoming()
            .map(|t| t.title.clone())
            .collect();
        assert_eq!(upcoming, ["C"]);
        assert_eq!(playback.duration(), Some(Duration::from_secs(180)));
    }

    #[test]
    fn toggling_pauses_and_resumes() {
        let (mut playback, log) = playback();
        playback.toggle();
        assert_eq!(playback.status(), Status::Stopped, "nothing queued");
        playback.play_list(tracks(&["a"]), 0);
        playback.toggle();
        assert_eq!(playback.status(), Status::Paused);
        playback.toggle();
        assert_eq!(playback.status(), Status::Playing);
        playback.stop();
        playback.toggle();
        assert_eq!(playback.status(), Status::Playing, "stopped starts again");
        assert_eq!(
            calls(&log),
            ["start a.mp3", "pause", "resume", "stop", "start a.mp3"]
        );
    }

    #[test]
    fn the_next_track_starts_when_one_ends() {
        let (mut playback, log) = playback();
        playback.play_list(tracks(&["a", "b"]), 0);
        push_event(&log, OutputEvent::Finished);
        playback.tick();
        assert_eq!(playback.current().unwrap().title, "B");
        push_event(&log, OutputEvent::Finished);
        playback.tick();
        assert_eq!(playback.status(), Status::Stopped, "end of the queue");
        assert_eq!(playback.current().unwrap().title, "B");
        assert_eq!(calls(&log), ["start a.mp3", "start b.mp3", "stop"]);
        assert_eq!(playback.position(), Duration::ZERO);
    }

    #[test]
    fn repeat_one_replays_and_repeat_all_wraps() {
        let (mut playback, log) = playback();
        playback.set_repeat(RepeatMode::One);
        playback.play_list(tracks(&["a", "b"]), 0);
        push_event(&log, OutputEvent::Finished);
        playback.tick();
        playback.set_repeat(RepeatMode::All);
        playback.next();
        push_event(&log, OutputEvent::Finished);
        playback.tick();
        assert_eq!(
            calls(&log),
            ["start a.mp3", "start a.mp3", "start b.mp3", "start a.mp3"]
        );
        assert_eq!(playback.repeat(), RepeatMode::All);
    }

    #[test]
    fn next_at_the_end_stops() {
        let (mut playback, log) = playback();
        playback.play_list(tracks(&["a"]), 0);
        playback.next();
        assert_eq!(playback.status(), Status::Stopped);
        assert_eq!(calls(&log), ["start a.mp3", "stop"]);
    }

    #[test]
    fn previous_restarts_after_three_seconds_and_goes_back_before() {
        let (mut playback, log) = playback();
        playback.play_list(tracks(&["a", "b"]), 1);
        log.lock().unwrap().position = Duration::from_secs(10);
        playback.previous();
        assert_eq!(playback.current().unwrap().title, "B");
        log.lock().unwrap().position = Duration::from_secs(1);
        playback.previous();
        assert_eq!(playback.current().unwrap().title, "A");
        playback.previous();
        assert_eq!(playback.current().unwrap().title, "A", "first track");
        assert_eq!(
            calls(&log),
            ["start b.mp3", "seek 0", "start a.mp3", "start a.mp3"]
        );
    }

    #[test]
    fn unplayable_formats_are_skipped_with_a_notice() {
        let (mut playback, log) = playback();
        let list = vec![track("a", "ape"), track("b", "flac"), track("c", "opus")];
        playback.play_list(list.clone(), 0);
        assert_eq!(calls(&log), ["start b.flac"]);
        let notices = playback.take_notices();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("APE files"), "{notices:?}");
        assert!(playback.take_notices().is_empty(), "taken once");

        playback.play_list(vec![list[0].clone(), list[2].clone()], 0);
        assert_eq!(playback.status(), Status::Stopped, "nothing playable");
        assert_eq!(playback.take_notices().len(), 2);
    }

    #[test]
    fn a_file_that_cannot_be_decoded_is_skipped() {
        let (mut playback, log) = playback();
        playback.play_list(tracks(&["a", "b"]), 0);
        push_event(&log, OutputEvent::Failed("bad data".into()));
        playback.tick();
        assert_eq!(playback.current().unwrap().title, "B");
        let notices = playback.take_notices();
        assert_eq!(
            notices,
            ["Skipped “A”: the file could not be opened or decoded."]
        );
        push_event(&log, OutputEvent::Failed("bad data".into()));
        playback.tick();
        assert_eq!(playback.status(), Status::Stopped);
        assert_eq!(calls(&log), ["start a.mp3", "start b.mp3", "stop"]);
    }

    #[test]
    fn a_failing_track_with_repeat_one_does_not_loop() {
        let (mut playback, log) = playback();
        playback.set_repeat(RepeatMode::One);
        playback.play_list(tracks(&["a"]), 0);
        push_event(&log, OutputEvent::Failed("bad".into()));
        playback.tick();
        assert_eq!(calls(&log), ["start a.mp3", "stop"]);
        assert_eq!(playback.status(), Status::Stopped);
        assert_eq!(playback.take_notices().len(), 2);
    }

    #[test]
    fn a_queue_where_everything_fails_stops_with_one_notice() {
        for repeat in [RepeatMode::All, RepeatMode::One] {
            let (mut playback, log) = playback();
            playback.set_repeat(repeat);
            playback.play_list(tracks(&["a", "b", "c", "d"]), 0);
            // The drive is gone: every file fails as soon as it is started.
            for _ in 0..20 {
                push_event(&log, OutputEvent::Failed("no such file".into()));
                playback.tick();
            }
            assert_eq!(playback.status(), Status::Stopped, "{repeat:?}");
            assert_eq!(
                calls(&log),
                [
                    "start a.mp3",
                    "start b.mp3",
                    "start c.mp3",
                    "start d.mp3",
                    "stop"
                ],
                "{repeat:?}"
            );
            let notices = playback.take_notices();
            assert_eq!(notices.len(), 2, "{notices:?}");
            assert!(notices[0].starts_with("Skipped “A”"), "{notices:?}");
            assert_eq!(notices[1], NOTHING_PLAYABLE);
        }
    }

    #[test]
    fn a_track_that_plays_resets_the_count_of_failures() {
        let (mut playback, log) = playback();
        playback.set_repeat(RepeatMode::All);
        playback.play_list(tracks(&["a", "b", "c"]), 0);
        push_event(&log, OutputEvent::Failed("bad".into()));
        playback.tick();
        push_event(&log, OutputEvent::Failed("bad".into()));
        playback.tick();
        push_event(&log, OutputEvent::Finished);
        playback.tick();
        push_event(&log, OutputEvent::Failed("bad".into()));
        playback.tick();
        assert_eq!(
            playback.status(),
            Status::Playing,
            "c played, so a and b may fail again"
        );
        assert_eq!(
            playback.take_notices().len(),
            2,
            "one per series of failures"
        );
    }

    #[test]
    fn a_device_that_appears_later_is_used() {
        let (mut output, log) = FakeOutput::with_log();
        output.available = false;
        let mut playback = Playback::new(Box::new(output), Rng::new(1));
        playback.play_list(tracks(&["a"]), 0);
        assert_eq!(playback.status(), Status::Stopped);
        assert_eq!(log.lock().unwrap().reconnects, 1);
        // Headphones are plugged in; the next attempt finds them.
        log.lock().unwrap().device_after_reconnect = true;
        playback.toggle();
        playback.tick();
        assert_eq!(playback.status(), Status::Playing);
        assert_eq!(calls(&log), ["start a.mp3"]);
        assert_eq!(
            playback.take_notices().len(),
            1,
            "the missing device was told once"
        );
    }

    #[test]
    fn events_while_stopped_are_ignored() {
        let (mut playback, log) = playback();
        playback.play_list(tracks(&["a", "b"]), 0);
        playback.stop();
        push_event(&log, OutputEvent::Finished);
        playback.tick();
        assert_eq!(playback.current().unwrap().title, "A");
        assert_eq!(calls(&log), ["start a.mp3", "stop"]);
    }

    #[test]
    fn volume_is_clamped_squared_and_muted() {
        let (mut playback, log) = playback();
        playback.set_volume(0.5);
        assert!((log.lock().unwrap().volume - 0.25).abs() < 1e-6);
        playback.set_volume(3.0);
        assert!((playback.volume() - 1.0).abs() < 1e-6);
        playback.set_volume(f32::NAN);
        assert!(
            (playback.volume() - 1.0).abs() < 1e-6,
            "invalid values are ignored"
        );
        playback.set_muted(true);
        assert!(playback.muted());
        assert!(log.lock().unwrap().volume.abs() < 1e-6);
        playback.set_muted(false);
        assert!((log.lock().unwrap().volume - 1.0).abs() < 1e-6);
    }

    #[test]
    fn seeking_and_jumping() {
        let (mut playback, log) = playback();
        playback.seek(Duration::from_secs(5));
        playback.play_list(tracks(&["a", "b", "c"]), 0);
        playback.seek(Duration::from_secs(42));
        playback.jump_ahead(1);
        assert_eq!(playback.current().unwrap().title, "C");
        assert_eq!(calls(&log), ["start a.mp3", "seek 42", "start c.mp3"]);
    }

    #[test]
    fn shuffle_is_passed_to_the_queue() {
        let (mut playback, _log) = playback();
        playback.set_shuffle(true);
        playback.play_list(tracks(&["a", "b", "c", "d"]), 2);
        assert!(playback.shuffle());
        assert_eq!(playback.current().unwrap().title, "C");
        assert_eq!(playback.queue().upcoming().count(), 3);
    }

    fn upcoming_titles(playback: &Playback) -> Vec<String> {
        playback
            .queue()
            .upcoming()
            .map(|track| track.title.to_string())
            .collect()
    }

    #[test]
    fn play_next_and_add_to_queue_start_an_empty_queue() {
        let (mut playback, log) = playback();
        playback.play_next(track("a", "mp3"));
        assert_eq!(playback.status(), Status::Playing);
        assert_eq!(playback.current().unwrap().title, "A");
        let (mut other, other_log) = self::playback();
        other.add_to_queue(track("b", "mp3"));
        assert_eq!(other.current().unwrap().title, "B");
        assert_eq!(calls(&log), ["start a.mp3"]);
        assert_eq!(calls(&other_log), ["start b.mp3"]);
    }

    #[test]
    fn play_next_and_add_to_queue_do_not_interrupt() {
        for shuffle in [false, true] {
            let (mut playback, log) = playback();
            playback.set_shuffle(shuffle);
            playback.play_list(tracks(&["a", "b", "c"]), 0);
            let current = playback.current().unwrap().title.clone();
            playback.add_to_queue(track("z", "mp3"));
            playback.play_next(track("x", "mp3"));
            assert_eq!(calls(&log).len(), 1, "only the first start");
            assert_eq!(playback.current().unwrap().title, current);
            let upcoming = upcoming_titles(&playback);
            assert_eq!(upcoming.len(), 4, "{upcoming:?}");
            assert_eq!(upcoming.first().map(String::as_str), Some("X"));
            assert_eq!(upcoming.last().map(String::as_str), Some("Z"));
            playback.next();
            assert_eq!(playback.current().unwrap().title, "X");
            assert_eq!(calls(&log), ["start x.mp3"]);
        }
    }

    #[test]
    fn a_track_added_after_the_queue_ended_plays_with_next() {
        let (mut playback, log) = playback();
        playback.play_list(tracks(&["a"]), 0);
        push_event(&log, OutputEvent::Finished);
        playback.tick();
        assert_eq!(playback.status(), Status::Stopped);
        playback.add_to_queue(track("b", "mp3"));
        assert_eq!(
            playback.status(),
            Status::Stopped,
            "nothing starts by itself"
        );
        playback.next();
        assert_eq!(playback.current().unwrap().title, "B");
        assert_eq!(playback.status(), Status::Playing);
    }

    #[test]
    fn a_restored_queue_waits_paused_and_continues_where_it_stopped() {
        let (mut playback, log) = playback();
        playback.restore(
            tracks(&["a", "b", "c"]),
            vec![0, 1, 2],
            Some(1),
            Duration::from_secs(42),
        );
        assert_eq!(playback.status(), Status::Paused);
        assert_eq!(playback.current().unwrap().title, "B");
        assert_eq!(playback.position(), Duration::from_secs(42));
        playback.tick();
        assert!(calls(&log).is_empty(), "nothing is started before play");
        assert!(playback.take_notices().is_empty());
        playback.toggle();
        assert_eq!(playback.status(), Status::Playing);
        assert_eq!(calls(&log), ["start b.mp3", "seek 42"]);
        log.lock().unwrap().position = Duration::from_secs(43);
        assert_eq!(playback.position(), Duration::from_secs(43));
        playback.pause();
        playback.pause();
        playback.play();
        playback.play();
        assert_eq!(calls(&log), ["pause", "resume"]);
    }

    #[test]
    fn a_restored_position_can_be_moved_before_playing() {
        let (mut playback, log) = playback();
        playback.restore(
            tracks(&["a", "b"]),
            vec![0, 1],
            Some(1),
            Duration::from_secs(600),
        );
        assert_eq!(
            playback.position(),
            Duration::from_secs(180),
            "not past the end of the track"
        );
        playback.seek(Duration::from_secs(20));
        assert_eq!(playback.position(), Duration::from_secs(20));
        // Previous after three seconds goes back to the start of the track, still paused.
        playback.previous();
        assert_eq!(playback.position(), Duration::ZERO);
        assert_eq!(playback.status(), Status::Paused);
        assert!(calls(&log).is_empty());
        playback.play();
        assert_eq!(calls(&log), ["start b.mp3"], "from the start: no seek");
    }

    #[test]
    fn a_restored_queue_without_a_current_track_starts_with_the_first() {
        let (mut playback, log) = playback();
        playback.restore(
            tracks(&["b", "c"]),
            vec![0, 1],
            None,
            Duration::from_secs(9),
        );
        assert_eq!(playback.status(), Status::Stopped);
        assert!(playback.current().is_none());
        assert_eq!(playback.queue().upcoming().count(), 2);
        assert_eq!(playback.position(), Duration::ZERO);
        playback.toggle();
        assert_eq!(playback.current().unwrap().title, "B");
        assert_eq!(calls(&log), ["start b.mp3"]);
    }

    #[test]
    fn editing_the_queue_never_interrupts_the_current_track() {
        for shuffle in [false, true] {
            let (mut playback, log) = playback();
            playback.set_shuffle(shuffle);
            playback.play_list(tracks(&["a", "b", "c", "d", "e"]), 0);
            let current = playback.current().unwrap().title.clone();
            let before = upcoming_titles(&playback);
            assert_eq!(calls(&log).len(), 1);

            let removed = playback.remove_upcoming(1).unwrap();
            assert_eq!(
                Some(removed.title.as_str()),
                before.get(1).map(String::as_str)
            );
            playback.play_upcoming_next(2);
            let next = upcoming_titles(&playback);
            assert_eq!(next.first(), before.get(3), "{shuffle}");
            playback.move_upcoming(0, 2);
            assert_eq!(upcoming_titles(&playback).get(2), before.get(3));
            assert_eq!(playback.current().unwrap().title, current);
            playback.clear_upcoming();
            assert!(upcoming_titles(&playback).is_empty());
            assert_eq!(playback.current().unwrap().title, current);
            assert!(calls(&log).is_empty(), "{shuffle}: no call to the output");
            assert_eq!(playback.status(), Status::Playing);
        }
    }

    #[test]
    fn without_a_device_nothing_starts_and_the_listener_is_told_once() {
        let (mut output, log) = FakeOutput::with_log();
        output.available = false;
        let mut playback = Playback::new(Box::new(output), Rng::new(1));
        assert!(!playback.has_output());
        playback.play_list(tracks(&["a"]), 0);
        playback.toggle();
        assert_eq!(playback.status(), Status::Stopped);
        assert_eq!(playback.take_notices().len(), 1);
        assert!(calls(&log).is_empty());
    }
}
