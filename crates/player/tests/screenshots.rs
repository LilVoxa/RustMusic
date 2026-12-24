//! Renders the main screens to PNG files for people to look at (not compared to anything).
//!
//! Run with `cargo test -p rustmusic --test screenshots -- --ignored`; the files go to the
//! folder named by `SCREENSHOT_DIR`, or `target/screenshots`. Rendering needs a wgpu adapter;
//! a software one (lavapipe) is enough.
//!
//! Most screens are rendered at 1280 × 800; the ones named `…-1920` at 1920 × 1080 and the
//! ones named `…-small` at the smallest window the player allows (900 × 600).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Role};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rustmusic_player::app::{AppOptions, Page, PlayerApp};
use rustmusic_player::discord::PresenceStatus;
use rustmusic_player::fixture;
use rustmusic_player::settings::{AppPaths, Settings, Theme};
use rustmusic_player::testing::FakeOutput;
use rustmusic_player::update::state::UpdateEvent;
use rustmusic_player::update::{CannotInstall, Outcome, RestartPlan, Version};

/// The usual size of the window, a large screen, and the smallest window (the minimum inner
/// size set in `native_options`).
const NORMAL: egui::Vec2 = egui::vec2(1280.0, 800.0);
const LARGE: egui::Vec2 = egui::vec2(1920.0, 1080.0);
const SMALL: egui::Vec2 = egui::vec2(900.0, 600.0);
/// A narrow, tall window.
const TALL: egui::Vec2 = egui::vec2(900.0, 1000.0);

fn output_folder() -> PathBuf {
    std::env::var_os("SCREENSHOT_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots"),
        PathBuf::from,
    )
}

fn make_harness(
    paths: &AppPaths,
    theme: Theme,
    output: FakeOutput,
    picker_start: PathBuf,
) -> Harness<'static, PlayerApp> {
    make_harness_at(paths, theme, output, picker_start, NORMAL, 1.0)
}

/// A harness with a window of `size` points, drawn at `pixels_per_point`.
fn make_harness_at(
    paths: &AppPaths,
    theme: Theme,
    output: FakeOutput,
    picker_start: PathBuf,
    size: egui::Vec2,
    pixels_per_point: f32,
) -> Harness<'static, PlayerApp> {
    let paths = paths.clone();
    let egui_theme = match theme {
        Theme::Dark => egui::Theme::Dark,
        Theme::Light => egui::Theme::Light,
    };
    Harness::builder()
        .with_size(size)
        .with_pixels_per_point(pixels_per_point)
        .with_theme(egui_theme)
        .with_max_steps(200)
        .with_step_dt(1.0 / 30.0)
        .allow_missing_glyphs()
        .with_render_cursor(false)
        .with_context_setup(|ctx| {
            // The same fallback fonts the real window gets from eframe.
            ctx.add_font_provider(Arc::new(
                egui_system_font_provider::SystemFontProvider::new(),
            ));
        })
        .wgpu()
        .build_eframe(move |cc| {
            PlayerApp::new(
                &cc.egui_ctx,
                AppOptions {
                    paths: paths.clone(),
                    output: Box::new(output),
                    music_folder: None,
                    picker_start: Some(picker_start),
                    online_allowed: false,
                    shuffle_seed: Some(3),
                    media: None,
                    scan_timing: rustmusic_player::watcher::ScanTiming::default(),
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
            )
        })
}

fn settle(harness: &mut Harness<'_, PlayerApp>, condition: impl Fn(&PlayerApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !(condition(harness.state()) && harness.state().covers_pending() == 0) {
        assert!(Instant::now() < deadline, "timed out");
        harness.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    // Hovering nothing: the pointer on the thin edge left of the sidebar, at any size.
    harness.hover_at(egui::pos2(3.0, 300.0));
    harness.run_ok();
    harness.step();
}

fn save(harness: &mut Harness<'_, PlayerApp>, name: &str) {
    let image = harness.render().expect("render the frame");
    let folder = output_folder();
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(format!("{name}.png"));
    image.save(&path).unwrap();
    println!("wrote {}", path.display());
}

fn write_settings(paths: &AppPaths, folder: Option<&Path>, theme: Theme) {
    Settings {
        music_folder: folder.map(Path::to_path_buf),
        // Shown as on; the tests never go online whatever the settings say.
        online: true,
        theme,
        volume: 0.7,
        ..Settings::default()
    }
    .save(paths.settings_file.as_ref().unwrap())
    .unwrap();
}

/// Changes the size of the window.
fn resize(harness: &mut Harness<'_, PlayerApp>, size: egui::Vec2) {
    harness.set_size(size);
    harness.run_ok();
}

/// Scrolls the home page back to its top.
fn home_to_top(harness: &mut Harness<'_, PlayerApp>) {
    for _ in 0..8 {
        harness
            .get_by_role_and_label(Role::Button, "Show all tracks")
            .scroll_up();
        harness.run_ok();
    }
}

fn open_search(harness: &mut Harness<'_, PlayerApp>) {
    harness.get_by_role(Role::TextInput).click();
    harness.run_ok();
}

fn click(harness: &mut Harness<'_, PlayerApp>, label: &str) {
    harness.get_by_role_and_label(Role::Button, label).click();
    harness.run_ok();
}

#[test]
#[ignore = "renders screenshots; run on demand"]
fn screenshots() {
    let work = tempfile::tempdir().unwrap();
    let music = work.path().join("Music");
    fixture::write_library(&music, true).unwrap();

    // Welcome.
    let welcome_paths = AppPaths::in_folder(&work.path().join("welcome-config"));
    write_settings(&welcome_paths, None, Theme::Dark);
    let (output, _log) = FakeOutput::with_log();
    let mut harness = make_harness(
        &welcome_paths,
        Theme::Dark,
        output,
        work.path().to_path_buf(),
    );
    settle(&mut harness, |_| true);
    save(&mut harness, "01-welcome");
    drop(harness);

    // The library, dark theme.
    let paths = AppPaths::in_folder(&work.path().join("config"));
    write_settings(&paths, Some(&music), Theme::Dark);
    let (output, log) = FakeOutput::with_log();
    let mut harness = make_harness(&paths, Theme::Dark, output, work.path().to_path_buf());
    settle(&mut harness, |app| {
        app.library().is_some() && !app.is_scanning()
    });
    save(&mut harness, "02-home");

    // The rest of the home page: the tracks and artists shelves.
    for _ in 0..6 {
        harness
            .get_by_role_and_label(Role::Button, "Show all artists")
            .scroll_down();
        harness.run_ok();
    }
    settle(&mut harness, |_| true);
    save(&mut harness, "02b-home-artists");

    click(&mut harness, "Recently Added");
    settle(&mut harness, |app| app.page() == &Page::RecentlyAdded);
    save(&mut harness, "03-recently-added");

    click(&mut harness, "Albums");
    settle(&mut harness, |app| app.page() == &Page::Albums);
    save(&mut harness, "04-albums");

    click(&mut harness, "Northern Lights");
    settle(&mut harness, |app| matches!(app.page(), Page::Album(_)));
    save(&mut harness, "05-album");

    click(&mut harness, "Artists");
    settle(&mut harness, |app| app.page() == &Page::Artists);
    save(&mut harness, "06-artists");

    // The tracks, with the "more" menu of a row open.
    click(&mut harness, "Tracks");
    settle(&mut harness, |app| app.page() == &Page::Tracks);
    click(&mut harness, "More options for Sandstorm");
    settle(&mut harness, |_| true);
    save(&mut harness, "07-tracks-menu");
    harness.key_press(egui::Key::Escape);
    harness.run_ok();

    // The search page, empty (its field focused), then with results.
    open_search(&mut harness);
    settle(&mut harness, |app| app.page() == &Page::Search);
    save(&mut harness, "08-search-empty");
    harness.get_by_role(Role::TextInput).type_text("night");
    settle(&mut harness, |app| app.search_text() == "night");
    save(&mut harness, "08b-search");

    // A large screen.
    resize(&mut harness, LARGE);
    click(&mut harness, "Home");
    home_to_top(&mut harness);
    settle(&mut harness, |app| app.page() == &Page::Home);
    save(&mut harness, "20-home-1920");
    click(&mut harness, "Albums");
    settle(&mut harness, |app| app.page() == &Page::Albums);
    save(&mut harness, "22-albums-1920");
    open_search(&mut harness);
    settle(&mut harness, |app| app.page() == &Page::Search);
    save(&mut harness, "23-search-1920");
    click(&mut harness, "Albums");
    click(&mut harness, "Golden Hour");
    click(&mut harness, "Play album");
    log.lock().unwrap().position = Duration::from_secs(74);
    settle(&mut harness, |app| app.playback().current().is_some());
    save(&mut harness, "21-album-1920");
    click(&mut harness, "Show the queue");
    settle(&mut harness, |_| true);
    save(&mut harness, "24-album-queue-1920");

    // Playing, with the queue open, at the usual size.
    resize(&mut harness, NORMAL);
    settle(&mut harness, |app| app.playback().current().is_some());
    save(&mut harness, "09-queue-playing");

    click(&mut harness, "Hide the queue");
    click(&mut harness, "Settings");
    settle(&mut harness, |app| app.page() == &Page::Settings);
    save(&mut harness, "10-settings");

    // The Updates section, up to date and then with a new version installed (the results are
    // injected: the screenshots never go online), and the notice on the home page.
    send_update(&mut harness, up_to_date());
    show_updates_section(&mut harness);
    save(&mut harness, "14-settings-updates");
    send_update(&mut harness, installed());
    show_updates_section(&mut harness);
    save(&mut harness, "15-settings-update-installed");
    click(&mut harness, "Home");
    home_to_top(&mut harness);
    settle(&mut harness, |app| app.page() == &Page::Home);
    save(&mut harness, "16-home-update-installed");
    click(&mut harness, "Later");
    settle(&mut harness, |app| !app.update_notice_visible());
    // A new version that could not be installed (here: a folder that cannot be written).
    send_update(&mut harness, available());
    settle(&mut harness, |app| app.update_notice_visible());
    save(&mut harness, "18-home-update-available");
    click(&mut harness, "Later");
    settle(&mut harness, |app| !app.update_notice_visible());

    // The Discord section, connected and with Discord not running (the screenshots never
    // connect to Discord: the status is shown as given).
    click(&mut harness, "Settings");
    settle(&mut harness, |app| app.page() == &Page::Settings);
    harness
        .state_mut()
        .show_discord_status(Some(PresenceStatus::Connected));
    show_discord_section(&mut harness);
    save(&mut harness, "19-settings-discord-connected");
    harness
        .state_mut()
        .show_discord_status(Some(PresenceStatus::NotRunning));
    show_discord_section(&mut harness);
    save(&mut harness, "19b-settings-discord-not-running");
    harness.state_mut().show_discord_status(None);

    // The smallest window, with the queue closed and open.
    resize(&mut harness, SMALL);
    click(&mut harness, "Home");
    home_to_top(&mut harness);
    settle(&mut harness, |app| app.page() == &Page::Home);
    save(&mut harness, "30-home-small");
    click(&mut harness, "Albums");
    click(&mut harness, "Northern Lights");
    settle(&mut harness, |app| matches!(app.page(), Page::Album(_)));
    save(&mut harness, "31-album-small");
    click(&mut harness, "Show the queue");
    settle(&mut harness, |_| true);
    save(&mut harness, "32-album-queue-small");

    // A narrow, tall window, as a window put beside another on a screen.
    resize(&mut harness, TALL);
    click(&mut harness, "Hide the queue");
    click(&mut harness, "Albums");
    settle(&mut harness, |app| app.page() == &Page::Albums);
    save(&mut harness, "33-albums-tall");

    // An artist page at the three sizes.
    for (size, name) in [
        (NORMAL, "50-artist"),
        (LARGE, "51-artist-1920"),
        (SMALL, "52-artist-small"),
    ] {
        resize(&mut harness, size);
        click(&mut harness, "Artists");
        click(&mut harness, "Aurora Fields");
        settle(&mut harness, |app| matches!(app.page(), Page::Artist(_)));
        save(&mut harness, name);
    }

    // A right-to-left artist and album playing, then the pointer on the artist's link in the
    // player (underlined).
    resize(&mut harness, NORMAL);
    click(&mut harness, "Albums");
    harness
        .get_by_role_and_label(Role::Button, "שירים מהים")
        .scroll_to_me();
    harness.run_ok();
    click(&mut harness, "שירים מהים");
    click(&mut harness, "Play album");
    settle(&mut harness, |app| {
        app.playback()
            .current()
            .is_some_and(|track| track.album.as_deref() == Some("שירים מהים"))
    });
    save(&mut harness, "53-player-right-to-left");
    let link = harness
        .get_by_role_and_label(Role::Link, "Artist: להקת הים")
        .rect();
    harness.hover_at(link.center());
    harness.run_ok();
    harness.run_ok();
    save(&mut harness, "54-player-link-hover");

    // The licences, opened from the settings' About group (the window stays open: this
    // harness ends here).
    click(&mut harness, "Settings");
    settle(&mut harness, |app| app.page() == &Page::Settings);
    harness
        .get_by_role_and_label(Role::Link, "Licences")
        .scroll_to_me();
    harness.run_ok();
    settle(&mut harness, |app| app.page() == &Page::Settings);
    save(&mut harness, "55-settings-about");
    harness
        .get_by_role_and_label(Role::Link, "Licences")
        .click();
    harness.run_ok();
    settle(&mut harness, |app| app.page() == &Page::Settings);
    save(&mut harness, "56-licences");
    drop(harness);

    // The top of an album's track list at twice the pixels, the first row current and
    // selected, the second under the pointer: the rows' fills reach further out than the
    // lines between them.
    let zoom_paths = AppPaths::in_folder(&work.path().join("zoom-config"));
    write_settings(&zoom_paths, Some(&music), Theme::Dark);
    let (output, _log) = FakeOutput::with_log();
    let mut harness = make_harness_at(
        &zoom_paths,
        Theme::Dark,
        output,
        work.path().to_path_buf(),
        egui::vec2(1000.0, 640.0),
        2.0,
    );
    settle(&mut harness, |app| {
        app.library().is_some() && !app.is_scanning()
    });
    click(&mut harness, "Albums");
    click(&mut harness, "Northern Lights");
    settle(&mut harness, |app| matches!(app.page(), Page::Album(_)));
    harness
        .get_by_role_and_label(Role::Button, "Polar Night")
        .scroll_to_me();
    harness.run_ok();
    click(&mut harness, "Polar Night");
    harness.key_press(egui::Key::Enter);
    harness.run_ok();
    settle(&mut harness, |app| app.playback().current().is_some());
    let second = harness
        .get_by_role_and_label(Role::Button, "Glass Harbour")
        .rect();
    harness.hover_at(second.center());
    harness.run_ok();
    save(&mut harness, "40-album-rows-2x");
    // The search field at twice the pixels, empty and with a text.
    open_search(&mut harness);
    settle(&mut harness, |app| app.page() == &Page::Search);
    save(&mut harness, "40b-search-2x");
    harness.get_by_role(Role::TextInput).type_text("night");
    settle(&mut harness, |app| app.search_text() == "night");
    save(&mut harness, "40c-search-typed-2x");
    drop(harness);

    // The light theme, while playing.
    let light_paths = AppPaths::in_folder(&work.path().join("light-config"));
    write_settings(&light_paths, Some(&music), Theme::Light);
    let (output, log) = FakeOutput::with_log();
    let mut harness = make_harness(
        &light_paths,
        Theme::Light,
        output,
        work.path().to_path_buf(),
    );
    settle(&mut harness, |app| {
        app.library().is_some() && !app.is_scanning()
    });
    click(&mut harness, "Albums");
    click(&mut harness, "Golden Hour");
    click(&mut harness, "Play album");
    log.lock().unwrap().position = Duration::from_secs(95);
    settle(&mut harness, |app| {
        matches!(app.page(), Page::Album(_)) && app.playback().current().is_some()
    });
    save(&mut harness, "13-album-light");

    click(&mut harness, "Albums");
    settle(&mut harness, |app| app.page() == &Page::Albums);
    save(&mut harness, "12-albums-light");

    click(&mut harness, "Home");
    settle(&mut harness, |app| app.page() == &Page::Home);
    save(&mut harness, "11-home-light");

    // The Updates section with a new version installed, light theme.
    send_update(&mut harness, installed());
    click(&mut harness, "Settings");
    settle(&mut harness, |app| app.page() == &Page::Settings);
    show_updates_section(&mut harness);
    save(&mut harness, "17-settings-update-installed-light");
    harness
        .state_mut()
        .show_discord_status(Some(PresenceStatus::Connected));
    show_discord_section(&mut harness);
    save(&mut harness, "19c-settings-discord-light");
    drop(harness);

    // A long album, whose page scrolls: unscrolled and scrolled, with a selected row and the
    // pointer over the list (so the scroll bar shows), at 1280 × 800, at 1690 × 900 and in the
    // light theme; the tracks table scrolled; the queue scrolled.
    let long_music = work.path().join("Long");
    fixture::write_library(&long_music, true).unwrap();
    fixture::write_long_album(&long_music, true).unwrap();
    for theme in [Theme::Dark, Theme::Light] {
        let long_paths = AppPaths::in_folder(&work.path().join(format!("long-{theme:?}")));
        write_settings(&long_paths, Some(&long_music), theme);
        let (output, _log) = FakeOutput::with_log();
        let mut harness = make_harness(&long_paths, theme, output, work.path().to_path_buf());
        settle(&mut harness, |app| {
            app.library().is_some() && !app.is_scanning()
        });
        click(&mut harness, "Albums");
        harness
            .get_by_role_and_label(Role::Button, fixture::LONG_ALBUM)
            .scroll_to_me();
        harness.run_ok();
        click(&mut harness, fixture::LONG_ALBUM);
        settle(&mut harness, |app| matches!(app.page(), Page::Album(_)));
        harness
            .get_by_role_and_label(Role::Button, "Second Coffee")
            .click();
        harness.run_ok();
        if theme == Theme::Dark {
            point_at(&mut harness, "Loading Dock");
            save(&mut harness, "41-album-long");
        }
        let at = harness
            .get_by_role_and_label(Role::Button, "Loading Dock")
            .rect()
            .center();
        wheel(&mut harness, at, 150.0);
        point_at(&mut harness, "Quiet Floor");
        if theme == Theme::Dark {
            save(&mut harness, "42-album-long-scrolled");
            resize(&mut harness, egui::vec2(1690.0, 900.0));
            point_at(&mut harness, "Quiet Floor");
            save(&mut harness, "43-album-long-scrolled-1690");
            resize(&mut harness, NORMAL);

            // The tracks table, scrolled, with a selected row.
            click(&mut harness, "Tracks");
            settle(&mut harness, |app| app.page() == &Page::Tracks);
            // Its rows are only laid out when in view: scroll first, then pick one.
            let at = harness
                .get_by_role_and_label(Role::Button, "Sandstorm")
                .rect()
                .center();
            wheel(&mut harness, at, 600.0);
            harness
                .get_by_role_and_label(Role::Button, "Night Bus")
                .click();
            harness.run_ok();
            point_at(&mut harness, "Night Bus");
            save(&mut harness, "45-tracks-scrolled");

            // The queue of the long album, scrolled.
            click(&mut harness, "Albums");
            harness
                .get_by_role_and_label(Role::Button, fixture::LONG_ALBUM)
                .scroll_to_me();
            harness.run_ok();
            click(&mut harness, fixture::LONG_ALBUM);
            settle(&mut harness, |app| matches!(app.page(), Page::Album(_)));
            click(&mut harness, "Play album");
            click(&mut harness, "Show the queue");
            settle(&mut harness, |app| app.playback().current().is_some());
            let at = harness
                .get_by_role_and_label(Role::Button, "Up next: Vending Machine")
                .rect()
                .center();
            wheel(&mut harness, at, 200.0);
            harness.hover_at(at);
            harness.run_ok();
            save(&mut harness, "46-queue-scrolled");
        } else {
            save(&mut harness, "44-album-long-scrolled-light");
        }
    }
}

/// Puts the pointer on the row named `label` (which shows the page's scroll bar) and lets the
/// interface settle, without moving it away as [`settle`] does.
fn point_at(harness: &mut Harness<'_, PlayerApp>, label: &str) {
    let at = harness
        .get_by_role_and_label(Role::Button, label)
        .rect()
        .center();
    harness.hover_at(at);
    harness.run_ok();
}

/// Turns the mouse wheel by `points` (down) with the pointer at `at`.
fn wheel(harness: &mut Harness<'_, PlayerApp>, at: egui::Pos2, points: f32) {
    harness.hover_at(at);
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -points),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run_ok();
    for _ in 0..30 {
        harness.step();
    }
    harness.run_ok();
}

/// A result of the update check, as the background check would send it.
fn send_update(harness: &mut Harness<'_, PlayerApp>, event: UpdateEvent) {
    harness.state().update_sender().send(event).unwrap();
    harness.step();
    harness.run_ok();
}

fn up_to_date() -> UpdateEvent {
    let running = Version::running();
    UpdateEvent::Finished(Outcome::UpToDate {
        current: running,
        latest: Some(running),
    })
}

fn available() -> UpdateEvent {
    let running = Version::running();
    UpdateEvent::Finished(Outcome::Available {
        version: Version::new(running.major, running.minor + 1, 0),
        reason: CannotInstall::NotWritable,
    })
}

fn installed() -> UpdateEvent {
    let running = Version::running();
    UpdateEvent::Finished(Outcome::Installed {
        version: Version::new(running.major, running.minor + 1, 0),
        restart: RestartPlan {
            program: PathBuf::from("/nowhere/rustmusic"),
            bundle: None,
        },
    })
}

/// Scrolls the settings so that the Updates section is in the middle of the window.
fn show_updates_section(harness: &mut Harness<'_, PlayerApp>) {
    harness
        .get_by_role_and_label(Role::CheckBox, "Update automatically")
        .scroll_to_me();
    harness.run_ok();
    settle(harness, |app| app.page() == &Page::Settings);
}

/// Scrolls the settings so that the Discord section is in the middle of the window.
fn show_discord_section(harness: &mut Harness<'_, PlayerApp>) {
    harness
        .get_by_role_and_label(Role::CheckBox, "Show what I'm listening to on Discord")
        .scroll_to_me();
    harness.run_ok();
    settle(harness, |app| app.page() == &Page::Settings);
}

// ----- Flacora -----

/// Opens a section of Flacora's page (the sidebar has a Settings button too).
fn flacora_tab(harness: &mut Harness<'_, PlayerApp>, section: &str) {
    let page = harness.state().page_area().unwrap();
    harness
        .query_all_by_role_and_label(Role::Button, section)
        .find(|node| page.contains(node.rect().center()))
        .unwrap()
        .click();
    harness.run_ok();
    settle(harness, |_| true);
}

/// Flacora's page, filled as after a while of use, in both themes and in the smallest window.
#[test]
#[ignore = "renders screenshots; run on demand"]
fn flacora_screenshots() {
    let work = tempfile::tempdir().unwrap();
    let music = work.path().join("Music");
    fixture::write_library(&music, true).unwrap();
    for theme in [Theme::Dark, Theme::Light] {
        let dark = theme == Theme::Dark;
        let name = |name: &str| {
            if dark {
                name.to_owned()
            } else {
                format!("{name}-light")
            }
        };
        let paths = AppPaths::in_folder(&work.path().join(format!("flacora-{theme:?}")));
        write_settings(&paths, Some(&music), theme);
        let (output, _log) = FakeOutput::with_log();
        let mut harness = make_harness(&paths, theme, output, work.path().to_path_buf());
        settle(&mut harness, |app| {
            app.library().is_some() && !app.is_scanning() && app.flacora().app.loaded
        });
        // Empty, as at the first start.
        click(&mut harness, "Flacora");
        settle(&mut harness, |app| app.page() == &Page::Flacora);
        if dark {
            save(&mut harness, "60-flacora-empty");
        }

        let downloads = work.path().join(format!("downloads-{theme:?}"));
        common::fill_flacora(&mut harness.state_mut().flacora_mut().app, &downloads);
        harness.state_mut().flacora_mut().app.url.text =
            "https://tidal.com/browse/track/251380836".to_owned();
        settle(&mut harness, |_| true);
        save(&mut harness, &name("61-flacora-downloads"));

        if dark {
            // The menu of a row, and the rest of the queue.
            click(&mut harness, "More options for Neon Rain");
            settle(&mut harness, |_| true);
            save(&mut harness, "61b-flacora-downloads-menu");
            harness.key_press(egui::Key::Escape);
            harness.run_ok();
            resize(&mut harness, SMALL);
            settle(&mut harness, |_| true);
            save(&mut harness, "61c-flacora-downloads-small");
            resize(&mut harness, NORMAL);
        }

        flacora_tab(&mut harness, "Catalog");
        save(&mut harness, &name("62-flacora-catalog"));
        if dark {
            // Only the albums of the result, each with its button to download it whole.
            flacora_tab(&mut harness, "Albums");
            save(&mut harness, "62b-flacora-catalog-albums");
            click(&mut harness, "All");
        }

        flacora_tab(&mut harness, "Library");
        settle(&mut harness, |app| {
            !app.flacora().app.library_files.is_empty()
        });
        save(&mut harness, &name("63-flacora-library"));
        if dark {
            let app = &mut harness.state_mut().flacora_mut().app;
            let entry = &app.history[1];
            app.track_inspector = Some((entry.date, entry.files[0].clone()));
            settle(&mut harness, |_| true);
            save(&mut harness, "63b-flacora-library-details");
            harness.state_mut().flacora_mut().app.track_inspector = None;
        }

        flacora_tab(&mut harness, "Extensions");
        if dark {
            harness.state_mut().flacora_mut().app.extension_settings = Some("lucida".to_owned());
            settle(&mut harness, |_| true);
        }
        save(&mut harness, &name("64-flacora-extensions"));

        flacora_tab(&mut harness, "Settings");
        save(&mut harness, &name("65-flacora-settings"));
        if dark {
            harness
                .get_by_role_and_label(Role::ComboBox, "File Name")
                .click();
            harness.run_ok();
            settle(&mut harness, |_| true);
            save(&mut harness, "65b-flacora-settings-dropdown");
            harness.key_press(egui::Key::Escape);
            harness.run_ok();

            // A notice with Undo, over the queue.
            flacora_tab(&mut harness, "Downloads");
            click(&mut harness, "Clear Finished");
            settle(&mut harness, |app| app.flacora().app.info.is_some());
            save(&mut harness, "66-flacora-notice");
        }
    }
}
