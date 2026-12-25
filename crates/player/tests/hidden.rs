//! What goes on while the window is minimised or hidden: eframe then calls only
//! `eframe::App::logic`, never `ui`. These tests drive the application without any window or
//! drawing, with a fake audio output and fake system media controls.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use rustmusic_player::app::{AppOptions, ListId, PlayerApp};
use rustmusic_player::fixture;
use rustmusic_player::media::{FakeMediaControls, FakeMediaLog, MediaCommand};
use rustmusic_player::playback::{OutputEvent, Status};
use rustmusic_player::settings::{AppPaths, Settings};
use rustmusic_player::testing::{FakeLog, FakeOutput};
use rustmusic_player::update::state::{UpdateEvent, UpdateStatus};
use rustmusic_player::update::{Outcome, Progress, RestartPlan, Version};
use rustmusic_player::watcher::ScanTiming;

struct Hidden {
    _work: tempfile::TempDir,
    paths: AppPaths,
    ctx: egui::Context,
    app: PlayerApp,
    output: Arc<Mutex<FakeLog>>,
    media: Arc<Mutex<FakeMediaLog>>,
}

/// An application on the fixture library, scanned with ticks only (nothing is ever drawn).
fn hidden_app() -> Hidden {
    let work = tempfile::tempdir().unwrap();
    let music = work.path().join("Music");
    fixture::write_library(&music, false).unwrap();
    let paths = AppPaths::in_folder(&work.path().join("config"));
    Settings {
        music_folder: Some(music),
        online: false,
        ..Settings::default()
    }
    .save(paths.settings_file.as_ref().unwrap())
    .unwrap();
    let (output, output_log) = FakeOutput::with_log();
    let (controls, media_log) = FakeMediaControls::with_log();
    let ctx = egui::Context::default();
    let mut app = PlayerApp::new(
        &ctx,
        AppOptions {
            paths: paths.clone(),
            output: Box::new(output),
            music_folder: None,
            picker_start: None,
            online_allowed: false,
            shuffle_seed: Some(5),
            media: Some(Box::new(controls)),
            scan_timing: ScanTiming::default(),
            updates_allowed: false,
            discord_allowed: false,
            flacora_home: Some(
                paths
                    .settings_file
                    .as_ref()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("flacora"),
            ),
            bundled_extensions: &[],
        },
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.library().is_none() || app.is_scanning() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the library"
        );
        app.tick(&ctx);
        std::thread::sleep(Duration::from_millis(5));
    }
    Hidden {
        _work: work,
        paths,
        ctx,
        app,
        output: output_log,
        media: media_log,
    }
}

impl Hidden {
    /// What eframe does for a hidden window: a logic pass and no ui pass.
    fn logic_pass(&mut self) {
        let mut frame = eframe::Frame::_new_kittest();
        let app = &mut self.app;
        // What the pass asks of the window (repaints, viewport commands) is not needed here.
        let _output = self.ctx.run_logic(&egui::RawInput::default(), |ctx| {
            eframe::App::logic(app, ctx, &mut frame);
        });
    }

    fn play_northern_lights(&mut self) {
        let id = self
            .app
            .library()
            .unwrap()
            .library
            .albums
            .iter()
            .find(|album| album.name == "Northern Lights")
            .unwrap()
            .id
            .clone();
        self.app.play_from(&ListId::Album(id), 0);
    }

    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut self.output.lock().unwrap().calls)
    }

    /// The title the system's media panel was last told about.
    fn published_title(&self) -> Option<String> {
        self.media
            .lock()
            .unwrap()
            .published
            .last()
            .cloned()
            .flatten()
            .map(|now| now.title)
    }

    fn current_title(&self) -> Option<String> {
        self.app
            .playback()
            .current()
            .map(|track| track.title.to_string())
    }
}

#[test]
fn a_hidden_window_goes_on_to_the_next_track_and_tells_the_system() {
    let mut hidden = hidden_app();
    hidden.play_northern_lights();
    hidden.logic_pass();
    assert_eq!(hidden.calls(), ["start 01.wav"]);
    assert_eq!(hidden.published_title().as_deref(), Some("Polar Night"));

    // The audio thread reports the end of the track (and asks for a repaint, which eframe
    // answers with a logic pass while the window is hidden).
    hidden
        .output
        .lock()
        .unwrap()
        .events
        .push(OutputEvent::Finished);
    hidden.logic_pass();
    assert_eq!(hidden.calls(), ["start 02.wav"]);
    assert_eq!(hidden.current_title().as_deref(), Some("Glass Harbour"));
    assert_eq!(hidden.app.playback().status(), Status::Playing);
    assert_eq!(hidden.published_title().as_deref(), Some("Glass Harbour"));

    // The queue was saved without any frame being drawn.
    let queue_file = hidden.paths.queue_file.clone().unwrap();
    assert!(queue_file.exists(), "{}", queue_file.display());
    let saved = std::fs::read_to_string(&queue_file).unwrap();
    assert!(saved.contains("02.wav"), "{saved}");
}

#[test]
fn media_keys_work_while_the_window_is_hidden() {
    let mut hidden = hidden_app();
    hidden.play_northern_lights();
    hidden.app.tick(&hidden.ctx);
    assert_eq!(hidden.calls(), ["start 01.wav"]);

    hidden
        .media
        .lock()
        .unwrap()
        .pending
        .push(MediaCommand::Toggle);
    hidden.app.tick(&hidden.ctx);
    assert_eq!(hidden.app.playback().status(), Status::Paused);
    assert_eq!(hidden.calls(), ["pause"]);

    hidden
        .media
        .lock()
        .unwrap()
        .pending
        .push(MediaCommand::Next);
    hidden.logic_pass();
    assert_eq!(hidden.current_title().as_deref(), Some("Glass Harbour"));
    assert_eq!(hidden.published_title().as_deref(), Some("Glass Harbour"));
    assert!(
        hidden.calls().iter().any(|call| call == "start 02.wav"),
        "the next track was started"
    );
}

#[test]
fn notices_from_a_hidden_window_are_kept_and_playback_goes_on() {
    let mut hidden = hidden_app();
    hidden.play_northern_lights();
    hidden.logic_pass();
    assert_eq!(hidden.calls(), ["start 01.wav"]);
    // The track cannot be decoded: playback skips to the next one and says so; the notice
    // waits for the window to be shown instead of expiring unseen.
    hidden
        .output
        .lock()
        .unwrap()
        .events
        .push(OutputEvent::Failed("bad data".to_owned()));
    hidden.logic_pass();
    assert_eq!(hidden.calls(), ["start 02.wav"]);
    assert_eq!(hidden.current_title().as_deref(), Some("Glass Harbour"));
    assert_eq!(hidden.app.notices().len(), 1, "{:?}", hidden.app.notices());
}

#[test]
fn an_update_result_is_taken_in_while_the_window_is_hidden() {
    let mut hidden = hidden_app();
    let sender = hidden.app.update_sender();
    sender
        .send(UpdateEvent::Progress(Progress::Installing(Version::new(
            9, 9, 9,
        ))))
        .unwrap();
    hidden.logic_pass();
    assert_eq!(
        hidden.app.update_status(),
        &UpdateStatus::Working(Progress::Installing(Version::new(9, 9, 9)))
    );
    sender
        .send(UpdateEvent::Finished(Outcome::Installed {
            version: Version::new(9, 9, 9),
            restart: RestartPlan {
                program: std::path::PathBuf::from("/nowhere/rustmusic"),
                bundle: None,
            },
        }))
        .unwrap();
    hidden.logic_pass();
    assert_eq!(
        hidden.app.update_status().text(),
        "9.9.9 is installed. Restart RustMusic to use it."
    );
    // The notice waits for the window to be shown.
    assert!(hidden.app.update_notice_visible());
    assert!(!hidden.app.restart_requested());
}

#[test]
fn discord_hears_of_a_track_change_while_the_window_is_hidden() {
    use rustmusic_player::discord::LOGO_URL;
    let mut hidden = hidden_app();
    let title = |hidden: &Hidden| {
        hidden
            .app
            .discord_activity()
            .map(|activity| activity.title.clone())
    };
    assert_eq!(title(&hidden), None, "nothing plays");
    hidden.play_northern_lights();
    hidden.logic_pass();
    assert_eq!(title(&hidden).as_deref(), Some("Polar Night"));
    let activity = hidden.app.discord_activity().unwrap();
    assert_eq!(activity.artist.as_deref(), Some("Aurora Fields"));
    // Covers are not looked up online here: the logo is shown.
    assert_eq!(activity.image, LOGO_URL);
    assert!(activity.start.is_some());

    // The track ends while the window is hidden: the next one is shown.
    hidden
        .output
        .lock()
        .unwrap()
        .events
        .push(OutputEvent::Finished);
    hidden.logic_pass();
    assert_eq!(title(&hidden).as_deref(), Some("Glass Harbour"));

    // Paused from the media keys: cleared.
    hidden
        .media
        .lock()
        .unwrap()
        .pending
        .push(MediaCommand::Pause);
    hidden.logic_pass();
    assert_eq!(title(&hidden), None);
}

#[test]
fn the_activity_sent_to_discord_has_no_picture_text_with_or_without_an_album() {
    use rustmusic_player::discord::activity::set_activity;
    let mut hidden = hidden_app();
    let sent = |hidden: &Hidden| {
        let activity = hidden.app.discord_activity().expect("an activity");
        set_activity(1, Some(activity), "1")
    };
    // A track of an album.
    hidden.play_northern_lights();
    hidden.logic_pass();
    let text = sent(&hidden);
    assert!(text.contains("Polar Night"), "{text}");
    assert!(!text.contains("large_text"), "{text}");
    assert!(!text.contains("Northern Lights"), "{text}");
    // A track without an album.
    let artist = hidden
        .app
        .library()
        .unwrap()
        .library
        .artists
        .iter()
        .find(|artist| artist.name == "Aurora Fields")
        .unwrap()
        .id
        .clone();
    hidden.app.play_from(&ListId::ArtistLoose(artist), 0);
    hidden.logic_pass();
    let text = sent(&hidden);
    assert!(text.contains("Demo Take 3"), "{text}");
    assert!(!text.contains("large_text"), "{text}");
}
