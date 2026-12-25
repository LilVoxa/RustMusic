//! Media keys and the system's "now playing": the keyboard's play/pause, next and previous keys
//! (and headset buttons) control the player even when its window is not in front, and the
//! system's media panel shows what plays.
//!
//! The system side goes through [`souvlaki`]: the System Media Transport Controls on Windows,
//! the Now Playing centre and remote commands on macOS, and MPRIS over D-Bus on Linux (with the
//! pure-Rust `zbus`, so no system library is needed). When the system's interface cannot be
//! set up, the player works as before and one line is logged.
//!
//! Two small traits keep it testable: [`MediaTarget`] is what a command acts on (the playback,
//! or a fake in tests), and [`SystemMediaControls`] is the system's side (the real one, or a
//! fake in the interface tests).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use rustmusic_core::covers::{embedded_cover, folder_cover, sniff_image_type};
use souvlaki::{MediaControlEvent, MediaMetadata, MediaPlayback, MediaPosition, SeekDirection};

use crate::audio::Repaint;
use crate::cover_store::{CoverStore, Stored};
use crate::playback::{Playback, Status};
use crate::views::track_artist;

/// How far the system's "fast forward" and "rewind" buttons move, when they do not say.
pub const SEEK_STEP: Duration = Duration::from_secs(10);
/// The player's name on D-Bus (`org.mpris.MediaPlayer2.rustmusic`) and in the system's panel.
pub const DBUS_NAME: &str = "rustmusic";
pub const DISPLAY_NAME: &str = "RustMusic";

/// What the system asks the player to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaCommand {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    Stop,
    SeekForward(Duration),
    SeekBackward(Duration),
    /// Go to this position in the current track.
    SetPosition(Duration),
    /// Bring the window to the front.
    Raise,
    /// Close the player.
    Quit,
}

/// The system's event as a command, or `None` for those the player does not handle.
pub fn command_from(event: MediaControlEvent) -> Option<MediaCommand> {
    Some(match event {
        MediaControlEvent::Play => MediaCommand::Play,
        MediaControlEvent::Pause => MediaCommand::Pause,
        MediaControlEvent::Toggle => MediaCommand::Toggle,
        MediaControlEvent::Next => MediaCommand::Next,
        MediaControlEvent::Previous => MediaCommand::Previous,
        MediaControlEvent::Stop => MediaCommand::Stop,
        MediaControlEvent::Seek(SeekDirection::Forward) => MediaCommand::SeekForward(SEEK_STEP),
        MediaControlEvent::Seek(SeekDirection::Backward) => MediaCommand::SeekBackward(SEEK_STEP),
        MediaControlEvent::SeekBy(SeekDirection::Forward, by) => MediaCommand::SeekForward(by),
        MediaControlEvent::SeekBy(SeekDirection::Backward, by) => MediaCommand::SeekBackward(by),
        MediaControlEvent::SetPosition(MediaPosition(position)) => {
            MediaCommand::SetPosition(position)
        }
        MediaControlEvent::Raise => MediaCommand::Raise,
        MediaControlEvent::Quit => MediaCommand::Quit,
        _ => return None,
    })
}

/// What a media command acts on.
pub trait MediaTarget {
    fn play(&mut self);
    fn pause(&mut self);
    fn toggle(&mut self);
    fn next(&mut self);
    fn previous(&mut self);
    fn stop(&mut self);
    /// The position in the current track.
    fn position(&self) -> Duration;
    /// The length of the current track, when known.
    fn duration(&self) -> Option<Duration>;
    fn seek(&mut self, position: Duration);
}

impl MediaTarget for Playback {
    fn play(&mut self) {
        Playback::play(self);
    }
    fn pause(&mut self) {
        Playback::pause(self);
    }
    fn toggle(&mut self) {
        Playback::toggle(self);
    }
    fn next(&mut self) {
        Playback::next(self);
    }
    fn previous(&mut self) {
        Playback::previous(self);
    }
    fn stop(&mut self) {
        Playback::stop(self);
    }
    fn position(&self) -> Duration {
        Playback::position(self)
    }
    fn duration(&self) -> Option<Duration> {
        Playback::duration(self)
    }
    fn seek(&mut self, position: Duration) {
        Playback::seek(self, position);
    }
}

/// Does what `command` asks to `target`. Returns false for the commands that are about the
/// window rather than playback ([`MediaCommand::Raise`] and [`MediaCommand::Quit`]).
pub fn apply(command: &MediaCommand, target: &mut impl MediaTarget) -> bool {
    match command {
        MediaCommand::Play => target.play(),
        MediaCommand::Pause => target.pause(),
        MediaCommand::Toggle => target.toggle(),
        MediaCommand::Next => target.next(),
        MediaCommand::Previous => target.previous(),
        MediaCommand::Stop => target.stop(),
        MediaCommand::SeekForward(by) => {
            let to = target.position().saturating_add(*by);
            // Past the end means the next track, as MPRIS asks.
            match target.duration() {
                Some(length) if to >= length => target.next(),
                _ => target.seek(to),
            }
        }
        MediaCommand::SeekBackward(by) => {
            let to = target.position().saturating_sub(*by);
            target.seek(to);
        }
        MediaCommand::SetPosition(to) => {
            // A position past the end is ignored, as MPRIS asks.
            if target.duration().is_none_or(|length| *to <= length) {
                target.seek(*to);
            }
        }
        MediaCommand::Raise | MediaCommand::Quit => return false,
    }
    true
}

/// What the system is told about the current track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NowPlaying {
    /// Identifies the track (its path).
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Album artist (or artist), for the cover found online.
    pub album_artist: Option<String>,
    pub duration: Option<Duration>,
    pub status: Status,
    pub position: Duration,
    /// The audio file, for its cover.
    pub file: PathBuf,
}

impl NowPlaying {
    /// The current track of `playback`, if any.
    pub fn of(playback: &Playback) -> Option<Self> {
        let track = playback.current()?;
        Some(Self {
            key: track.path.to_string(),
            title: track.title.to_string(),
            artist: track_artist(track).to_owned(),
            album: track.album.as_deref().unwrap_or_default().to_owned(),
            album_artist: track
                .album_artist
                .as_ref()
                .or(track.artist.as_ref())
                .map(ToString::to_string),
            duration: playback.duration(),
            status: playback.status(),
            position: playback.position(),
            file: PathBuf::from(&track.path),
        })
    }
}

/// The system's side: commands come from it, and it is told what plays.
pub trait SystemMediaControls {
    /// The commands received since the last call.
    fn poll(&mut self) -> Vec<MediaCommand>;
    /// Tells the system what plays (`None`: nothing). Called every frame; only changes are
    /// passed on.
    fn publish(&mut self, now: Option<&NowPlaying>);
}

/// What has to be told to the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Updates {
    /// The track (title, artist, album, length) changed.
    pub metadata: bool,
    /// Playing, paused or stopped changed, or the position jumped.
    pub playback: bool,
}

/// How far the position may drift from where it should be before it is told again (the
/// systems move it on by themselves while playing).
const POSITION_TOLERANCE: Duration = Duration::from_millis(1500);

/// Remembers what the system was told, to tell it only what changed.
#[derive(Debug, Default)]
pub struct Publisher {
    told: Option<Told>,
}

#[derive(Debug, Clone)]
struct Told {
    track: Option<(String, String, String, String, Option<Duration>)>,
    status: Status,
    position: Duration,
    at: Instant,
}

impl Publisher {
    /// What to tell the system about `now` at `instant`; it then counts as told.
    pub fn updates(&mut self, now: Option<&NowPlaying>, instant: Instant) -> Updates {
        let track = now.map(|now| {
            (
                now.key.clone(),
                now.title.clone(),
                now.artist.clone(),
                now.album.clone(),
                now.duration,
            )
        });
        let status = now.map_or(Status::Stopped, |now| now.status);
        let position = now.map_or(Duration::ZERO, |now| now.position);
        let updates = match &self.told {
            None => Updates {
                metadata: true,
                playback: true,
            },
            Some(told) => {
                let metadata = told.track != track;
                let expected = if told.status == Status::Playing {
                    told.position + instant.saturating_duration_since(told.at)
                } else {
                    told.position
                };
                let drift = position.abs_diff(expected);
                Updates {
                    metadata,
                    playback: metadata || told.status != status || drift > POSITION_TOLERANCE,
                }
            }
        };
        if updates.playback || updates.metadata {
            self.told = Some(Told {
                track,
                status,
                position,
                at: instant,
            });
        }
        updates
    }
}

/// The system's media controls, through `souvlaki`.
pub struct OsMediaControls {
    controls: souvlaki::MediaControls,
    commands: Receiver<MediaCommand>,
    publisher: Publisher,
    description: String,
    covers: Option<CoverFinder>,
    /// The cover of the current track, as an address for the system.
    cover_url: Option<String>,
    last: Option<NowPlaying>,
}

impl OsMediaControls {
    /// Sets up the system's media controls. `window` is the window's handle (needed on
    /// Windows). Covers are written to `cover_folder` for the system to show; `store_folder`
    /// holds the covers found online.
    pub fn start(
        window: Option<*mut std::ffi::c_void>,
        repaint: Repaint,
        cover_folder: Option<PathBuf>,
        store_folder: Option<PathBuf>,
    ) -> Result<Self, String> {
        let (dbus_name, description) = system_name()?;
        if cfg!(windows) && window.is_none() {
            return Err("the window has no handle for the media controls".to_owned());
        }
        let config = souvlaki::PlatformConfig {
            display_name: DISPLAY_NAME,
            dbus_name: &dbus_name,
            hwnd: window,
        };
        let mut controls =
            souvlaki::MediaControls::new(config).map_err(|error| error.to_string())?;
        let (sender, commands) = mpsc::channel();
        controls
            .attach(move |event| {
                if let Some(command) = command_from(event) {
                    // The window may be gone; then nobody needs the command.
                    let _ = sender.send(command);
                    repaint();
                }
            })
            .map_err(|error| error.to_string())?;
        check_registered(&dbus_name)?;
        Ok(Self {
            controls,
            commands,
            publisher: Publisher::default(),
            description,
            covers: cover_folder.map(|folder| CoverFinder::new(folder, store_folder)),
            cover_url: None,
            last: None,
        })
    }

    /// Which interface of the system is used, in a few words.
    pub fn description(&self) -> &str {
        &self.description
    }

    fn send_metadata(&mut self, now: Option<&NowPlaying>) {
        let title = now.map(|now| now.title.as_str()).unwrap_or_default();
        let artist = now.map(|now| now.artist.as_str()).unwrap_or_default();
        let album = now.map(|now| now.album.as_str()).unwrap_or_default();
        let duration = now.and_then(|now| now.duration);
        let metadata = |cover_url| MediaMetadata {
            title: Some(title),
            artist: Some(artist),
            album: Some(album),
            cover_url,
            duration,
        };
        let result = self
            .controls
            .set_metadata(metadata(self.cover_url.as_deref()));
        if let Err(error) = result {
            log::debug!("cannot tell the system what plays: {error}");
            if self.cover_url.is_some() {
                // Perhaps the cover: try once more without it.
                let _ = self.controls.set_metadata(metadata(None));
            }
        }
    }

    fn send_playback(&mut self, now: Option<&NowPlaying>) {
        let playback = match now {
            Some(now) if now.status == Status::Playing => MediaPlayback::Playing {
                progress: Some(MediaPosition(now.position)),
            },
            Some(now) if now.status == Status::Paused => MediaPlayback::Paused {
                progress: Some(MediaPosition(now.position)),
            },
            _ => MediaPlayback::Stopped,
        };
        if let Err(error) = self.controls.set_playback(playback) {
            log::debug!("cannot tell the system the playback state: {error}");
        }
    }
}

impl SystemMediaControls for OsMediaControls {
    fn poll(&mut self) -> Vec<MediaCommand> {
        self.commands.try_iter().collect()
    }

    fn publish(&mut self, now: Option<&NowPlaying>) {
        let updates = self.publisher.updates(now, Instant::now());
        let new_track = self.last.as_ref().map(|last| &last.key) != now.map(|now| &now.key);
        if new_track {
            self.cover_url = None;
            if let (Some(covers), Some(now)) = (&mut self.covers, now) {
                covers.find(now);
            }
        }
        self.last = now.cloned();
        let cover_found = self
            .covers
            .as_mut()
            .and_then(CoverFinder::take)
            .filter(|(key, _)| now.is_some_and(|now| now.key == *key))
            .map(|(_, url)| url);
        if let Some(url) = cover_found {
            self.cover_url = Some(url);
            self.send_metadata(now);
        } else if updates.metadata {
            self.send_metadata(now);
        }
        if updates.playback {
            self.send_playback(now);
        }
    }
}

/// The D-Bus name to use and a description of the interface, checking first that there is a
/// session bus (souvlaki's D-Bus thread would otherwise stop with an error message).
#[cfg(all(unix, not(target_os = "macos")))]
fn system_name() -> Result<(String, String), String> {
    let connection = zbus::blocking::Connection::session()
        .map_err(|error| format!("no D-Bus session bus ({error})"))?;
    let bus = zbus::blocking::fdo::DBusProxy::new(&connection)
        .map_err(|error| format!("the D-Bus session bus does not answer ({error})"))?;
    // A second RustMusic takes a name of its own, as MPRIS allows.
    let plain = format!("org.mpris.MediaPlayer2.{DBUS_NAME}");
    let taken = zbus::names::BusName::try_from(plain.as_str())
        .ok()
        .and_then(|name| bus.name_has_owner(name).ok())
        .unwrap_or(false);
    let name = if taken {
        format!("{DBUS_NAME}.instance{}", std::process::id())
    } else {
        DBUS_NAME.to_owned()
    };
    let description = format!("MPRIS on the D-Bus session bus as org.mpris.MediaPlayer2.{name}");
    Ok((name, description))
}

#[cfg(windows)]
fn system_name() -> Result<(String, String), String> {
    Ok((
        DBUS_NAME.to_owned(),
        "the System Media Transport Controls of Windows".to_owned(),
    ))
}

#[cfg(target_os = "macos")]
fn system_name() -> Result<(String, String), String> {
    Ok((
        DBUS_NAME.to_owned(),
        "the Now Playing centre and remote commands of macOS".to_owned(),
    ))
}

#[cfg(not(any(unix, windows)))]
fn system_name() -> Result<(String, String), String> {
    Err("this system has no media controls RustMusic can use".to_owned())
}

/// On Linux, waits a moment for the player's name to appear on the bus.
#[cfg(all(unix, not(target_os = "macos")))]
fn check_registered(dbus_name: &str) -> Result<(), String> {
    let full = format!("org.mpris.MediaPlayer2.{dbus_name}");
    let connection = zbus::blocking::Connection::session()
        .map_err(|error| format!("no D-Bus session bus ({error})"))?;
    let bus = zbus::blocking::fdo::DBusProxy::new(&connection)
        .map_err(|error| format!("the D-Bus session bus does not answer ({error})"))?;
    let name = zbus::names::BusName::try_from(full.as_str()).map_err(|error| error.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if bus.name_has_owner(name.clone()).unwrap_or(false) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("{full} did not appear on the D-Bus session bus"))
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn check_registered(_dbus_name: &str) -> Result<(), String> {
    Ok(())
}

/// Finds the cover of the current track on a thread of its own, as a file the system can read.
struct CoverFinder {
    folder: PathBuf,
    store_folder: Option<PathBuf>,
    serial: u64,
    sender: Sender<(u64, String, String)>,
    results: Receiver<(u64, String, String)>,
}

impl CoverFinder {
    fn new(folder: PathBuf, store_folder: Option<PathBuf>) -> Self {
        let (sender, results) = mpsc::channel();
        Self {
            folder,
            store_folder,
            serial: 0,
            sender,
            results,
        }
    }

    /// Starts looking for the cover of `now`.
    fn find(&mut self, now: &NowPlaying) {
        self.serial = self.serial.wrapping_add(1);
        let serial = self.serial;
        let sender = self.sender.clone();
        let folder = self.folder.clone();
        let store_folder = self.store_folder.clone();
        let now = now.clone();
        let spawned = std::thread::Builder::new()
            .name("rustmusic-media-cover".to_owned())
            .spawn(move || {
                let artist = now.album_artist.as_deref();
                let album = (!now.album.is_empty()).then_some(now.album.as_str());
                let found = cover_file(
                    &now.file,
                    artist,
                    album,
                    store_folder.as_deref(),
                    &folder,
                    serial,
                );
                if let Some(path) = found {
                    let _ = sender.send((serial, now.key, file_url(&path)));
                }
            });
        if let Err(error) = spawned {
            log::debug!("cannot look for the cover for the media controls: {error}");
        }
    }

    /// The cover found for the latest track asked for, as (track key, address).
    fn take(&mut self) -> Option<(String, String)> {
        let mut found = None;
        while let Ok((serial, key, url)) = self.results.try_recv() {
            if serial == self.serial {
                found = Some((key, url));
            }
        }
        found
    }
}

/// The cover of `file` as a file: the image file next to it as it is, or the embedded picture
/// (or the cover found online earlier) written to `folder`.
fn cover_file(
    file: &Path,
    artist: Option<&str>,
    album: Option<&str>,
    store_folder: Option<&Path>,
    folder: &Path,
    serial: u64,
) -> Option<PathBuf> {
    let bytes = embedded_cover(file).map(|cover| cover.bytes);
    let bytes = match bytes {
        Some(bytes) => Some(bytes),
        None => {
            if let Some(path) = folder_cover(file) {
                return Some(path);
            }
            match (store_folder, artist, album) {
                (Some(store), Some(artist), Some(album)) => {
                    match CoverStore::new(store.to_path_buf()).lookup(artist, album) {
                        Stored::Image(bytes) => Some(bytes),
                        _ => None,
                    }
                }
                _ => None,
            }
        }
    }?;
    let extension = match sniff_image_type(&bytes)? {
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        _ => "jpg",
    };
    // Two names in turn, so that the system can still read the previous one.
    let path = folder.join(format!("now-playing-{}.{extension}", serial % 2));
    std::fs::create_dir_all(folder).ok()?;
    std::fs::write(&path, &bytes)
        .inspect_err(|error| log::debug!("cannot write {}: {error}", path.display()))
        .ok()?;
    Some(path)
}

/// The address of a local file for the system's media panel.
pub fn file_url(path: &Path) -> String {
    if cfg!(windows) {
        // souvlaki takes what follows `file://` as a Windows path.
        format!("file://{}", path.display())
    } else {
        let mut url = String::from("file://");
        for byte in path.to_string_lossy().bytes() {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
                url.push(char::from(byte));
            } else {
                url.push_str(&format!("%{byte:02X}"));
            }
        }
        url
    }
}

/// Sets up the system's media controls for the real window, and a line saying whether it
/// worked (for the log and the self-test).
pub fn start_for_window(
    cc: &eframe::CreationContext<'_>,
    cover_folder: Option<PathBuf>,
    store_folder: Option<PathBuf>,
) -> (Option<OsMediaControls>, String) {
    let ctx = cc.egui_ctx.clone();
    let repaint: Repaint = std::sync::Arc::new(move || ctx.request_repaint());
    match OsMediaControls::start(window_handle(cc), repaint, cover_folder, store_folder) {
        Ok(controls) => {
            let line = format!("media controls: set up ({})", controls.description());
            log::info!("{line}");
            (Some(controls), line)
        }
        Err(reason) => {
            let line = format!("media controls: not set up ({reason})");
            log::warn!("{line}; media keys and the system's media panel are not available");
            (None, line)
        }
    }
}

#[cfg(windows)]
fn window_handle(cc: &eframe::CreationContext<'_>) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as *mut std::ffi::c_void),
        _ => None,
    }
}

#[cfg(not(windows))]
fn window_handle(_cc: &eframe::CreationContext<'_>) -> Option<*mut std::ffi::c_void> {
    None
}

/// What a [`FakeMediaControls`] was told, and the commands it will hand out (for tests).
#[derive(Debug, Default)]
pub struct FakeMediaLog {
    pub pending: Vec<MediaCommand>,
    pub published: Vec<Option<NowPlaying>>,
}

/// A [`SystemMediaControls`] that records what it is told in a shared [`FakeMediaLog`].
pub struct FakeMediaControls {
    pub log: std::sync::Arc<std::sync::Mutex<FakeMediaLog>>,
}

impl FakeMediaControls {
    pub fn with_log() -> (Self, std::sync::Arc<std::sync::Mutex<FakeMediaLog>>) {
        let log = std::sync::Arc::new(std::sync::Mutex::new(FakeMediaLog::default()));
        (
            Self {
                log: std::sync::Arc::clone(&log),
            },
            log,
        )
    }
}

impl SystemMediaControls for FakeMediaControls {
    fn poll(&mut self) -> Vec<MediaCommand> {
        let mut log = self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut log.pending)
    }

    fn publish(&mut self, now: Option<&NowPlaying>) {
        let mut log = self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Only a new track or a new state (not the position moving on).
        let summary = |now: Option<&NowPlaying>| now.map(|now| (now.key.clone(), now.status));
        if log.published.last().map(|last| summary(last.as_ref())) != Some(summary(now)) {
            log.published.push(now.cloned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake playback that records what it is asked to do.
    #[derive(Default)]
    struct Fake {
        calls: Vec<String>,
        position: Duration,
        duration: Option<Duration>,
    }

    impl MediaTarget for Fake {
        fn play(&mut self) {
            self.calls.push("play".into());
        }
        fn pause(&mut self) {
            self.calls.push("pause".into());
        }
        fn toggle(&mut self) {
            self.calls.push("toggle".into());
        }
        fn next(&mut self) {
            self.calls.push("next".into());
        }
        fn previous(&mut self) {
            self.calls.push("previous".into());
        }
        fn stop(&mut self) {
            self.calls.push("stop".into());
        }
        fn position(&self) -> Duration {
            self.position
        }
        fn duration(&self) -> Option<Duration> {
            self.duration
        }
        fn seek(&mut self, position: Duration) {
            self.calls.push(format!("seek {}", position.as_secs()));
        }
    }

    fn run(events: Vec<MediaControlEvent>, fake: &mut Fake) -> Vec<bool> {
        events
            .into_iter()
            .filter_map(command_from)
            .map(|command| apply(&command, fake))
            .collect()
    }

    #[test]
    fn system_events_become_playback_actions() {
        let mut fake = Fake {
            position: Duration::from_secs(30),
            duration: Some(Duration::from_secs(200)),
            ..Fake::default()
        };
        let handled = run(
            vec![
                MediaControlEvent::Play,
                MediaControlEvent::Pause,
                MediaControlEvent::Toggle,
                MediaControlEvent::Next,
                MediaControlEvent::Previous,
                MediaControlEvent::Stop,
                MediaControlEvent::Seek(SeekDirection::Forward),
                MediaControlEvent::Seek(SeekDirection::Backward),
                MediaControlEvent::SeekBy(SeekDirection::Forward, Duration::from_secs(5)),
                MediaControlEvent::SeekBy(SeekDirection::Backward, Duration::from_secs(50)),
                MediaControlEvent::SetPosition(MediaPosition(Duration::from_secs(120))),
            ],
            &mut fake,
        );
        assert!(handled.iter().all(|handled| *handled));
        assert_eq!(
            fake.calls,
            [
                "play", "pause", "toggle", "next", "previous", "stop", "seek 40", "seek 20",
                "seek 35", "seek 0", "seek 120"
            ]
        );
    }

    #[test]
    fn seeking_past_the_end_moves_on_and_a_position_past_it_is_ignored() {
        let mut fake = Fake {
            position: Duration::from_secs(195),
            duration: Some(Duration::from_secs(200)),
            ..Fake::default()
        };
        run(
            vec![
                MediaControlEvent::Seek(SeekDirection::Forward),
                MediaControlEvent::SetPosition(MediaPosition(Duration::from_secs(201))),
            ],
            &mut fake,
        );
        assert_eq!(fake.calls, ["next"]);
        let mut unknown = Fake::default();
        run(
            vec![MediaControlEvent::SetPosition(MediaPosition(
                Duration::from_secs(5),
            ))],
            &mut unknown,
        );
        assert_eq!(unknown.calls, ["seek 5"], "the length is not known");
    }

    #[test]
    fn window_events_are_left_to_the_window_and_others_ignored() {
        let mut fake = Fake::default();
        let handled = run(
            vec![MediaControlEvent::Raise, MediaControlEvent::Quit],
            &mut fake,
        );
        assert_eq!(handled, [false, false]);
        assert!(fake.calls.is_empty());
        assert_eq!(command_from(MediaControlEvent::SetVolume(0.5)), None);
        assert_eq!(command_from(MediaControlEvent::OpenUri("x".into())), None);
        assert_eq!(command_from(MediaControlEvent::SetShuffle(true)), None);
    }

    #[test]
    fn the_real_playback_follows_the_commands() {
        use crate::queue::Rng;
        use crate::testing::FakeOutput;
        use rustmusic_core::library::{FileInfo, track_from};

        let (output, log) = FakeOutput::with_log();
        let mut playback = Playback::new(Box::new(output), Rng::new(1));
        let tracks: Vec<_> = ["a", "b"]
            .iter()
            .map(|name| {
                let info = FileInfo {
                    title: Some((*name).to_owned()),
                    duration_ms: Some(100_000),
                    ..FileInfo::default()
                };
                std::sync::Arc::new(track_from(Path::new(&format!("/m/{name}.mp3")), 1, &info))
            })
            .collect();
        playback.play_list(tracks, 0);
        for command in [
            MediaCommand::Toggle,
            MediaCommand::Toggle,
            MediaCommand::Pause,
            MediaCommand::Play,
            MediaCommand::SetPosition(Duration::from_secs(50)),
            MediaCommand::Next,
            MediaCommand::Stop,
        ] {
            assert!(apply(&command, &mut playback));
        }
        assert_eq!(
            std::mem::take(&mut log.lock().unwrap().calls),
            [
                "start a.mp3",
                "pause",
                "resume",
                "pause",
                "resume",
                "seek 50",
                "start b.mp3",
                "stop"
            ]
        );
        assert_eq!(playback.status(), Status::Stopped);
    }

    fn now(key: &str, status: Status, position: u64) -> NowPlaying {
        NowPlaying {
            key: key.into(),
            title: key.to_uppercase(),
            artist: "Artist".into(),
            album: "Album".into(),
            album_artist: None,
            duration: Some(Duration::from_secs(200)),
            status,
            position: Duration::from_secs(position),
            file: PathBuf::from(key),
        }
    }

    #[test]
    fn only_changes_are_told_to_the_system() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut publisher = Publisher::default();
        let first = publisher.updates(Some(&now("a", Status::Playing, 0)), at(0));
        assert_eq!(
            first,
            Updates {
                metadata: true,
                playback: true
            }
        );
        // Playing on: the system moves the position on by itself.
        assert_eq!(
            publisher.updates(Some(&now("a", Status::Playing, 10)), at(10)),
            Updates::default()
        );
        // A seek: the position jumped.
        let seek = publisher.updates(Some(&now("a", Status::Playing, 100)), at(11));
        assert_eq!(
            seek,
            Updates {
                metadata: false,
                playback: true
            }
        );
        // Paused: the state changed; staying paused changes nothing.
        assert!(
            publisher
                .updates(Some(&now("a", Status::Paused, 101)), at(12))
                .playback
        );
        assert_eq!(
            publisher.updates(Some(&now("a", Status::Paused, 101)), at(60)),
            Updates::default()
        );
        // Another track.
        let next = publisher.updates(Some(&now("b", Status::Playing, 0)), at(61));
        assert!(next.metadata && next.playback);
        // Nothing plays any more.
        let none = publisher.updates(None, at(62));
        assert!(none.metadata && none.playback);
        assert_eq!(publisher.updates(None, at(90)), Updates::default());
    }

    #[test]
    fn file_addresses_are_escaped() {
        if cfg!(windows) {
            assert_eq!(
                file_url(Path::new(r"C:\Users\Me\cover 1.jpg")),
                r"file://C:\Users\Me\cover 1.jpg"
            );
        } else {
            assert_eq!(
                file_url(Path::new("/home/me/My Music/été.jpg")),
                "file:///home/me/My%20Music/%C3%A9t%C3%A9.jpg"
            );
        }
    }

    #[test]
    fn a_cover_is_written_for_the_system() {
        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("music");
        let out = dir.path().join("cache").join("now-playing");
        let picture = crate::fixture::cover_bytes(0.3, 1, 64, image::ImageFormat::Png).unwrap();
        let with_picture = music.join("with.wav");
        crate::fixture::write_track(
            &with_picture,
            &crate::fixture::TrackSpec {
                title: "With",
                artist: "A",
                album: "B",
                album_artist: None,
                number: 1,
                year: 2020,
                genre: "Pop",
                seconds: 1,
                picture: Some(&picture),
            },
        )
        .unwrap();
        let written = cover_file(&with_picture, None, None, None, &out, 3).unwrap();
        assert_eq!(written, out.join("now-playing-1.png"));
        assert_eq!(std::fs::read(&written).unwrap(), picture);

        // A folder image is used as it is.
        let plain = music.join("plain.wav");
        std::fs::write(&plain, crate::fixture::wav_bytes(1)).unwrap();
        assert_eq!(cover_file(&plain, None, None, None, &out, 4), None);
        std::fs::write(music.join("cover.png"), &picture).unwrap();
        assert_eq!(
            cover_file(&plain, None, None, None, &out, 4),
            Some(music.join("cover.png"))
        );
    }
}
