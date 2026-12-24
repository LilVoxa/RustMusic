//! A download that looks after itself: the next best quality, then the next extension, a wait
//! when the network is gone, and an extension that is stuck. The extensions are small scripts
//! that are really started; nothing goes online.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use flacora::app::{App, Tx};
use flacora::extension_updates::CheckState;
use flacora::jobs::Status;
use flacora::output::{Folders, Layout};
use flacora::store::{self, Paths, Settings};

/// What a stand-in extension does with a link.
enum Does<'a> {
    /// Says this and fails.
    Fails(&'a str),
    /// Fails like that in Hi-Res, and saves a file in CD quality.
    OnlyCd(&'a str),
    /// Fails like that the first time, then saves a file.
    FailsOnce(&'a str),
    Saves,
    /// Its site has had too many requests, and asks to wait for an hour.
    AsksToWait,
    /// Never says anything again.
    Hangs,
}

/// How long the site of [`Does::AsksToWait`] asks to wait, in seconds.
const HOUR: u32 = 3600;

/// The lines of a script: for Windows, then for the others.
fn script(does: &Does<'_>) -> String {
    let error = |code: &str| {
        format!(r#"@flacora {{"event":"error","code":"{code}","message":"Said {code}"}}"#)
    };
    let wait = format!(
        r#"@flacora {{"event":"error","code":"rate_limited","message":"Slow down","retry_after":{HOUR}}}"#
    );
    let saved = r#"@flacora {"event":"saved","path":"song.flac"}"#;
    // Called as: <url> --output <folder> [--quality <quality>], or --status.
    if cfg!(windows) {
        let save = format!("echo music> \"%~3\\song.flac\"\r\necho {saved}\r\nexit /b 0\r\n");
        let fail = |code: &str| format!("echo {}\r\nexit /b 1\r\n", error(code));
        let body = match does {
            Does::Fails(code) => fail(code),
            Does::OnlyCd(code) => {
                format!(
                    "if \"%~5\"==\"cd\" goto save\r\n{}:save\r\n{save}",
                    fail(code)
                )
            }
            Does::FailsOnce(code) => format!(
                "if exist once goto save\r\necho 1> once\r\n{}:save\r\n{save}",
                fail(code)
            ),
            Does::Saves => save,
            Does::AsksToWait => format!("echo {wait}\r\nexit /b 1\r\n"),
            Does::Hangs => "ping -n 120 127.0.0.1 > nul\r\n".to_owned(),
        };
        format!("@echo off\r\nif \"%~1\"==\"--status\" exit /b 0\r\n{body}")
    } else {
        let save = format!("echo music > \"$3/song.flac\"\necho '{saved}'\nexit 0\n");
        let fail = |code: &str| format!("echo '{}'\nexit 1\n", error(code));
        let body = match does {
            Does::Fails(code) => fail(code),
            Does::OnlyCd(code) => {
                format!("if [ \"$5\" != cd ]; then\n{}fi\n{save}", fail(code))
            }
            Does::FailsOnce(code) => {
                format!(
                    "if [ ! -e once ]; then\ntouch once\n{}fi\n{save}",
                    fail(code)
                )
            }
            Does::Saves => save,
            Does::AsksToWait => format!("echo '{wait}'\nexit 1\n"),
            Does::Hangs => "sleep 120\n".to_owned(),
        };
        format!("#!/bin/sh\nif [ \"$1\" = --status ]; then exit 0; fi\n{body}")
    }
}

fn install(paths: &Paths, id: &str, does: &Does<'_>) {
    let folder = paths.extension(id);
    std::fs::create_dir_all(&folder).unwrap();
    let program = if cfg!(windows) { "run.cmd" } else { "run.sh" };
    let file = folder.join(program);
    std::fs::write(&file, script(does)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let options = if matches!(does, Does::OnlyCd(_)) {
        serde_json::json!([{
            "key": "quality", "label": "Quality", "default": "hires",
            "args": ["--quality", "{value}"],
            "choices": [{"value": "cd", "label": "CD", "audio_quality": "cd"},
                        {"value": "hires", "label": "Hi-Res", "audio_quality": "hires"}]
        }])
    } else {
        serde_json::json!([])
    };
    let mut executable = serde_json::Map::new();
    executable.insert(
        flacora::extensions::platform().to_owned(),
        program.to_owned().into(),
    );
    let manifest = serde_json::json!({
        "id": id, "name": id, "version": "1.0.0", "kind": "downloader",
        "description": "stand-in", "services": ["Tidal"], "hosts": ["tidal.com"],
        "executable": executable, "args": ["{url}", "--output", "{output}"],
        "status": ["--status"], "options": options,
    });
    std::fs::write(folder.join("extension.json"), manifest.to_string()).unwrap();
}

struct Downloads {
    app: App,
    clock: f64,
    music: PathBuf,
    _folder: tempfile::TempDir,
}

/// An engine with these extensions, by the order they are tried in, and one track queued.
fn downloads(extensions: &[(&str, Does<'_>)]) -> Downloads {
    let folder = tempfile::tempdir().unwrap();
    let music = folder.path().join("Music");
    let paths = Paths {
        root: folder.path().join("flacora"),
    };
    for (id, does) in extensions {
        install(&paths, id, does);
    }
    store::save_settings(
        &paths,
        &Settings {
            output: music.clone(),
            layout: Layout {
                folders: Folders::ArtistAlbum,
                ..Layout::default()
            },
            ..Settings::default()
        },
    )
    .unwrap();
    let mut app = App::default();
    app.paths = paths;
    // Never looks for new versions online.
    app.extension_update_check = CheckState::Checking;
    app.connect(Arc::new(|| {}));
    let mut downloads = Downloads {
        app,
        clock: 0.0,
        music,
        _folder: folder,
    };
    downloads.wait("the extensions", |app| {
        app.loaded && app.checking.is_empty() && app.installed.len() == extensions.len()
    });
    downloads
        .app
        .quick_queue_catalog_track("https://tidal.com/track/1".to_owned(), "Song".to_owned());
    downloads
}

impl Downloads {
    fn step(&mut self) {
        self.clock += 0.02;
        self.app.drain_with(self.clock, &mut Tx::default());
    }

    fn wait(&mut self, what: &str, ready: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready(&self.app) {
            assert!(
                Instant::now() < deadline,
                "waiting for {what}: {:?} {:?}",
                self.app.jobs.first().map(|job| &job.status),
                self.app.jobs.first().map(|job| &job.log)
            );
            self.step();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn finish(&mut self) -> &Status {
        self.wait("the download", |app| app.jobs[0].is_finished());
        &self.app.jobs[0].status
    }

    fn assert_saved_by(&mut self, extension: &str) {
        let end = self.finish().clone();
        assert_eq!(end, Status::Done, "{:?}", self.app.jobs[0].log);
        assert_eq!(self.app.jobs[0].extension.manifest.id, extension);
        let file = self.app.jobs[0].main_file().unwrap().to_owned();
        assert!(Path::new(&file).is_file(), "{file}");
        assert!(Path::new(&file).starts_with(&self.music), "{file}");
    }
}

#[test]
fn a_track_that_is_not_in_hi_res_comes_in_cd_quality() {
    let mut downloads = downloads(&[
        ("alpha", Does::OnlyCd("quality_unavailable")),
        ("beta", Does::Saves),
    ]);
    downloads.assert_saved_by("alpha");
}

#[test]
fn when_an_extension_fails_the_next_one_takes_the_link() {
    let mut downloads = downloads(&[
        ("alpha", Does::Fails("unknown")),
        ("beta", Does::Fails("service_unavailable")),
        ("gamma", Does::Saves),
    ]);
    downloads.assert_saved_by("gamma");
}

#[test]
fn when_all_fail_it_says_which_were_tried() {
    let mut downloads = downloads(&[
        ("alpha", Does::Fails("unknown")),
        ("beta", Does::Fails("not_found")),
    ]);
    assert_eq!(
        downloads.finish(),
        &Status::Failed("Said not_found (tried alpha, beta)".to_owned())
    );
    assert!(
        downloads.app.connection_may_be_why(),
        "alpha gave no reason"
    );
    // Asked for again, it is no longer failed.
    let id = downloads.app.jobs[0].id;
    downloads.app.retry_job(id);
    assert!(!downloads.app.connection_may_be_why());
    // Not for ever: a user who has to sign in does it once, not for each extension.
    let mut downloads = self::downloads(&[
        ("alpha", Does::Fails("login_required")),
        ("beta", Does::Saves),
    ]);
    assert_eq!(
        downloads.finish(),
        &Status::Failed("Said login_required".to_owned())
    );
    assert!(!downloads.app.connection_may_be_why());
    // Nor when the track is simply not there.
    let mut downloads = self::downloads(&[("alpha", Does::Fails("not_found"))]);
    assert_eq!(
        downloads.finish(),
        &Status::Failed("Said not_found".to_owned())
    );
    assert!(!downloads.app.connection_may_be_why());
}

#[test]
fn a_lost_network_is_waited_for() {
    let mut downloads = downloads(&[("alpha", Does::FailsOnce("network")), ("beta", Does::Saves)]);
    downloads.wait("the pause", |app| app.jobs[0].attempts.is_waiting());
    assert_eq!(downloads.app.jobs[0].status, Status::Queued);
    let wait = downloads.app.watch_jobs(Instant::now()).unwrap();
    assert!(wait <= Duration::from_secs(5), "{wait:?}");
    assert!(downloads.app.jobs[0].attempts.is_waiting(), "not yet");
    std::thread::sleep(wait);
    downloads.app.watch_jobs(Instant::now());
    downloads.assert_saved_by("alpha");
}

#[test]
fn an_album_does_not_wait_an_hour_for_one_site() {
    let queue_more = |downloads: &mut Downloads| {
        for track in 2..5 {
            downloads.app.quick_queue_catalog_track(
                format!("https://tidal.com/track/{track}"),
                "Song".to_owned(),
            );
        }
        downloads.wait("the album", |app| {
            app.jobs.iter().all(flacora::jobs::Job::is_finished)
        });
    };
    // The next extension takes the whole album.
    let mut album = downloads(&[("alpha", Does::AsksToWait), ("beta", Does::Saves)]);
    queue_more(&mut album);
    for job in &album.app.jobs {
        assert_eq!(job.status, Status::Done, "{:?}", job.log);
        assert_eq!(job.extension.manifest.id, "beta");
    }
    // With no other extension, it says so at once.
    let mut alone = downloads(&[("alpha", Does::AsksToWait)]);
    queue_more(&mut alone);
    assert_eq!(
        alone.app.jobs[3].status,
        Status::Failed("alpha asks to wait 60 minutes".to_owned())
    );
}

#[test]
fn an_extension_that_is_stuck_is_stopped() {
    let mut downloads = downloads(&[("alpha", Does::Hangs), ("beta", Does::Saves)]);
    downloads.wait("the start", |app| app.jobs[0].is_running());
    downloads.app.watch_jobs(Instant::now());
    std::thread::sleep(Duration::from_millis(300));
    downloads.step();
    assert!(downloads.app.jobs[0].is_running(), "it has its time");
    downloads
        .app
        .watch_jobs(Instant::now() + Duration::from_secs(16 * 60));
    downloads.assert_saved_by("beta");
}

#[test]
fn a_track_is_queued_once() {
    let mut downloads = downloads(&[("alpha", Does::Saves)]);
    for link in [
        "https://tidal.com/track/1",
        "https://www.tidal.com/browse/track/1?utm_source=x",
    ] {
        downloads
            .app
            .quick_queue_catalog_track(link.to_owned(), "Song".to_owned());
        assert_eq!(downloads.app.jobs.len(), 1);
    }
    downloads.assert_saved_by("alpha");
    // Once it is done, it can be downloaded again.
    downloads
        .app
        .quick_queue_catalog_track("https://tidal.com/track/1".to_owned(), "Song".to_owned());
    assert_eq!(downloads.app.jobs.len(), 2);
}
