//! Interface tests: the real application, driven through the accessibility tree with
//! `egui_kittest`, on a generated library and with a fake audio output.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, Modifiers, Role};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable};
use rustmusic_player::app::{AppOptions, Page, PlayerApp};
use rustmusic_player::fixture;
use rustmusic_player::layout::{PAGE_TOP, SHELL_GAP, SIDEBAR_WIDTH};
use rustmusic_player::media::{FakeMediaControls, MediaCommand};
use rustmusic_player::playback::Status;
use rustmusic_player::settings::{AppPaths, Settings, Theme};
use rustmusic_player::testing::{FakeLog, FakeOutput};
use rustmusic_player::titlebar;
use rustmusic_player::update::state::UpdateEvent;
use rustmusic_player::update::{CannotInstall, Outcome, Progress, RestartPlan, Version};
use rustmusic_player::views::TrackColumn;
use rustmusic_player::watcher::{ScanTiming, WatchProblem};

/// A generated library and the folders of one test run.
struct Fixture {
    _work: tempfile::TempDir,
    music: PathBuf,
    paths: AppPaths,
    picker_start: PathBuf,
    tracks: usize,
}

fn fixture() -> Fixture {
    let work = tempfile::tempdir().unwrap();
    let music = work.path().join("library").join("My Music");
    let summary = fixture::write_library(&music, false).unwrap();
    let paths = AppPaths::in_folder(&work.path().join("config"));
    Fixture {
        picker_start: work.path().join("library"),
        music,
        paths,
        tracks: summary.tracks,
        _work: work,
    }
}

/// Writes settings with the given music folder (online extras off: tests never go online).
fn write_settings(paths: &AppPaths, folder: Option<&Path>) {
    let settings = Settings {
        music_folder: folder.map(Path::to_path_buf),
        online: false,
        ..Settings::default()
    };
    settings
        .save(paths.settings_file.as_ref().unwrap())
        .unwrap();
}

fn make_harness(fixture: &Fixture, output: FakeOutput) -> Harness<'static, PlayerApp> {
    harness_with(fixture, output, |_| {})
}

/// A harness whose options are changed by `configure` first.
fn harness_with(
    fixture: &Fixture,
    output: FakeOutput,
    configure: impl FnOnce(&mut AppOptions) + 'static,
) -> Harness<'static, PlayerApp> {
    let paths = fixture.paths.clone();
    let picker_start = fixture.picker_start.clone();
    Harness::builder()
        .with_size(egui::vec2(1280.0, 800.0))
        .with_max_steps(64)
        .with_step_dt(1.0 / 30.0)
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let mut options = AppOptions {
                paths: paths.clone(),
                output: Box::new(output),
                music_folder: None,
                picker_start: Some(picker_start),
                online_allowed: false,
                shuffle_seed: Some(7),
                media: None,
                scan_timing: ScanTiming::default(),
                updates_allowed: false,
                discord_allowed: false,
                flacora_home: Some(
                    fixture
                        .paths
                        .settings_file
                        .as_ref()
                        .unwrap()
                        .parent()
                        .unwrap()
                        .join("flacora"),
                ),
                bundled_extensions: &[],
            };
            configure(&mut options);
            PlayerApp::new(&cc.egui_ctx, options)
        })
}

/// Scan timing short enough for tests.
fn quick_scans() -> ScanTiming {
    ScanTiming {
        quiet: Duration::from_millis(300),
        longest_wait: Duration::from_secs(5),
        ..ScanTiming::default()
    }
}

/// A harness on the fixture library, scanned and ready, with options changed by `configure`.
fn loaded_with(
    configure: impl FnOnce(&mut AppOptions) + 'static,
) -> (Fixture, Harness<'static, PlayerApp>, Arc<Mutex<FakeLog>>) {
    let fixture = fixture();
    write_settings(&fixture.paths, Some(&fixture.music));
    let (output, log) = FakeOutput::with_log();
    let mut harness = harness_with(&fixture, output, configure);
    wait_for(&mut harness, "the library", |app| {
        app.library().is_some() && !app.is_scanning()
    });
    (fixture, harness, log)
}

/// A harness on the fixture library, scanned and ready.
fn loaded() -> (Fixture, Harness<'static, PlayerApp>, Arc<Mutex<FakeLog>>) {
    let fixture = fixture();
    write_settings(&fixture.paths, Some(&fixture.music));
    let (output, log) = FakeOutput::with_log();
    let mut harness = make_harness(&fixture, output);
    wait_for(&mut harness, "the library", |app| {
        app.library().is_some() && !app.is_scanning()
    });
    (fixture, harness, log)
}

/// Steps the harness until `condition` holds, then lets it settle.
fn wait_for(
    harness: &mut Harness<'_, PlayerApp>,
    what: &str,
    condition: impl Fn(&PlayerApp) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition(harness.state()) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        harness.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    harness.run_ok();
}

/// Steps the harness until a button named `label` is shown.
fn wait_for_button(harness: &mut Harness<'_, PlayerApp>, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while harness
        .query_by_role_and_label(Role::Button, label)
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the button {label}"
        );
        harness.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    harness.run_ok();
}

fn calls(log: &Arc<Mutex<FakeLog>>) -> Vec<String> {
    std::mem::take(&mut log.lock().unwrap().calls)
}

fn button<'a>(harness: &'a Harness<'_, PlayerApp>, label: &'a str) -> egui_kittest::Node<'a> {
    harness.get_by_role_and_label(Role::Button, label)
}

/// Clicks a button of the page itself, where the sidebar has one with the same name.
fn press_on_page(harness: &mut Harness<'_, PlayerApp>, label: &str) {
    let page = harness.state().page_area().unwrap();
    harness
        .query_all_by_role_and_label(Role::Button, label)
        .find(|node| page.contains(node.rect().center()))
        .unwrap()
        .click();
    harness.run_ok();
}

/// Opens one of the pages of the sidebar.
fn open_page(harness: &mut Harness<'_, PlayerApp>, label: &str) {
    button(harness, label).click();
    harness.run_ok();
}

/// The titles of the tracks after the current one.
fn upcoming(harness: &Harness<'_, PlayerApp>) -> Vec<String> {
    harness
        .state()
        .playback()
        .queue()
        .upcoming()
        .map(|track| track.title.to_string())
        .collect()
}

#[test]
fn the_welcome_screen_chooses_a_folder() {
    let fixture = fixture();
    let (output, _log) = FakeOutput::with_log();
    let mut harness = make_harness(&fixture, output);
    harness.run();
    assert!(harness.state().library().is_none());
    harness.get_by_label("Welcome to RustMusic");

    button(&harness, "Choose music folder…").click();
    harness.run();
    assert!(harness.state().is_picker_open());
    wait_for_button(&mut harness, "My Music");
    button(&harness, "My Music").click();
    harness.run_ok();
    // Inside the folder, its sub-folders are listed.
    wait_for_button(&mut harness, "Aurora Fields");
    button(&harness, "Use this folder").click();
    harness.run_ok();
    wait_for(&mut harness, "the library", |app| {
        app.library().is_some() && !app.is_scanning()
    });
    let app = harness.state();
    assert!(!app.is_picker_open());
    assert_eq!(
        app.settings()
            .music_folder
            .as_deref()
            .map(|p| p.file_name().unwrap().to_owned()),
        Some("My Music".into())
    );
    assert_eq!(app.library().unwrap().library.tracks.len(), fixture.tracks);

    // The choice is remembered.
    let (settings, _) = Settings::load(fixture.paths.settings_file.as_ref().unwrap());
    assert!(settings.music_folder.unwrap().ends_with("My Music"));
}

#[test]
fn albums_show_as_cards_and_open_an_album_page() {
    let (_fixture, mut harness, _log) = loaded();
    assert_eq!(harness.state().page(), &Page::Home, "the first page");
    open_page(&mut harness, "Albums");
    assert_eq!(harness.state().page(), &Page::Albums);
    for name in [
        "Northern Lights",
        "Midnight Avenue",
        "東京の夜",
        "Electric Garden",
    ] {
        button(&harness, name);
    }
    button(&harness, "Northern Lights").click();
    harness.run_ok();
    assert!(matches!(harness.state().page(), Page::Album(_)));
    button(&harness, "Play album");
    for title in ["Polar Night", "Glass Harbour", "Afterglow"] {
        button(&harness, title);
    }
    harness.get_by_label("Ambient · 2019");
    harness.get_by_label("5 tracks · 0 min");
    harness.get_by_role_and_label(Role::Link, "Aurora Fields");
    // The album page has no back button: Escape goes back.
    harness.key_press(Key::Escape);
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Albums);
}

#[test]
fn playing_a_track_updates_the_player_and_the_queue() {
    let (_fixture, mut harness, log) = loaded();
    harness.get_by_label("Nothing playing");
    open_page(&mut harness, "Albums");
    button(&harness, "Northern Lights").click();
    harness.run_ok();
    button(&harness, "Play album").click();
    harness.run_ok();
    assert_eq!(calls(&log), ["start 01.wav"]);
    assert_eq!(harness.state().playback().status(), Status::Playing);
    button(&harness, "Now playing: Polar Night by Aurora Fields");
    button(&harness, "Pause");

    button(&harness, "Show the queue").click();
    harness.run_ok();
    button(&harness, "Playing: Polar Night");
    for next in ["Glass Harbour", "Snowfield", "Lanterns", "Afterglow"] {
        button(&harness, &format!("Up next: {next}"));
    }

    // Space pauses and resumes.
    harness.key_press(Key::Space);
    harness.run_ok();
    assert_eq!(harness.state().playback().status(), Status::Paused);
    button(&harness, "Play");
    harness.key_press(Key::Space);
    harness.run_ok();
    assert_eq!(harness.state().playback().status(), Status::Playing);

    button(&harness, "Next").click();
    harness.run_ok();
    button(&harness, "Now playing: Glass Harbour by Aurora Fields");
    assert_eq!(calls(&log), ["pause", "resume", "start 02.wav"]);

    // The end of a track starts the next one by itself.
    log.lock()
        .unwrap()
        .events
        .push(rustmusic_player::playback::OutputEvent::Finished);
    harness.step();
    harness.run_ok();
    button(&harness, "Now playing: Snowfield by Aurora Fields");

    // Selecting a row and pressing Enter plays it, and queues the rest of its list.
    button(&harness, "Lanterns").click();
    harness.run_ok();
    harness.key_press(Key::Enter);
    harness.run_ok();
    button(&harness, "Now playing: Lanterns by Aurora Fields");
    button(&harness, "Up next: Afterglow");
    assert!(harness.query_by_label("Up next: Polar Night").is_none());

    // Shuffle and repeat are switches of the player.
    button(&harness, "Shuffle: off").click();
    harness.run_ok();
    assert!(harness.state().playback().shuffle());
    button(&harness, "Repeat: off").click();
    harness.run_ok();
    button(&harness, "Repeat: all").click();
    harness.run_ok();
    button(&harness, "Repeat: one");
    let settings = harness.state().settings();
    assert!(settings.shuffle);
    assert_eq!(settings.repeat, rustmusic_player::queue::RepeatMode::One);
}

/// Opens the search page from the sidebar and types `text` in its field.
fn search_for(harness: &mut Harness<'_, PlayerApp>, text: &str) {
    let field = harness.get_by_role(Role::TextInput);
    field.click();
    harness.run_ok();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness.get_by_role(Role::TextInput).type_text(text);
    harness.run_ok();
}

#[test]
fn a_click_on_the_search_field_opens_the_search_page() {
    let (_fixture, mut harness, _log) = loaded();
    // The field is in the sidebar, whatever the page.
    assert_eq!(harness.state().page(), &Page::Home);
    assert!(!harness.get_by_role(Role::TextInput).is_focused());
    open_search(&mut harness);
    assert_eq!(harness.state().page(), &Page::Search);
    harness.get_by_role_and_label(Role::Label, "Search");
    assert!(harness.get_by_role(Role::TextInput).is_focused());
    harness.get_by_label("Type the name of an artist, an album or a track.");
    // Typing shows results at once, without pressing Enter.
    harness.get_by_role(Role::TextInput).type_text("harbour");
    harness.run_ok();
    harness.get_by_label("Tracks (1)");
    button(&harness, "Glass Harbour");
    button(&harness, "More options for Glass Harbour");
    // The cross empties the field and gives the hint back.
    button(&harness, "Clear the search").click();
    harness.run_ok();
    assert_eq!(harness.state().search_text(), "");
    harness.get_by_label("Type the name of an artist, an album or a track.");
}

#[test]
fn search_narrows_the_lists() {
    let (_fixture, mut harness, _log) = loaded();
    search_for(&mut harness, "aurora");
    assert_eq!(harness.state().search_text(), "aurora");
    harness.get_by_role_and_label(Role::Label, "Search");
    harness.get_by_label("Artists (1)");
    harness.get_by_label("Albums (1)");
    harness.get_by_label("Tracks (6)");
    button(&harness, "Northern Lights");
    button(&harness, "Demo Take 3");
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Midnight Avenue")
            .is_none()
    );

    // An album found opens its page; the mouse's back button returns to the results.
    button(&harness, "Northern Lights").click();
    harness.run_ok();
    assert!(matches!(harness.state().page(), Page::Album(_)));
    press_mouse_back(&mut harness);
    assert_eq!(harness.state().page(), &Page::Search);
    harness.get_by_label("Albums (1)");

    // Non-Latin names are found too.
    search_for(&mut harness, "ветер");
    button(&harness, "Сибирский ветер");
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Northern Lights")
            .is_none()
    );

    // Nothing found.
    search_for(&mut harness, "zzzz");
    harness.get_by_label("Nothing matches “zzzz”.");
}

/// Opens the search page with a click on the search field, and lets the field settle.
fn open_search(harness: &mut Harness<'_, PlayerApp>) {
    harness.get_by_role(Role::TextInput).click();
    harness.run_ok();
    harness.step();
    harness.run_ok();
}

/// Types `text` into the focused search field, replacing what it holds, and lets the field
/// settle.
fn type_into_search(harness: &mut Harness<'_, PlayerApp>, text: &str) {
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness.event(egui::Event::Text(text.to_owned()));
    harness.run_ok();
    harness.step();
    harness.run_ok();
}

#[test]
fn the_search_field_starts_at_the_left_and_centres_its_height() {
    use rustmusic_player::sidebar::SearchFieldGeometry;
    let (_fixture, mut harness, _log) = loaded();
    open_search(&mut harness);
    // The magnifier 12 points from the field's left side, the text 8 points after it, and
    // both in the middle of the field's height. The text's rectangle is the row of its line
    // (as high as one line of its font), not the letters' own box.
    let at_the_left = |geometry: SearchFieldGeometry, case: &str| {
        let SearchFieldGeometry {
            field,
            magnifier,
            text,
        } = geometry;
        assert!(
            (magnifier.left() - (field.left() + 12.0)).abs() <= 0.5,
            "{case}: magnifier {magnifier:?}, field {field:?}"
        );
        assert!(
            (magnifier.center().y - field.center().y).abs() <= 1.0,
            "{case}: magnifier {magnifier:?}, field {field:?}"
        );
        assert!(
            (text.center().y - field.center().y).abs() <= 1.0,
            "{case}: text {text:?}, field {field:?}"
        );
        assert!(text.height() > 10.0, "{case}: a real row: {text:?}");
    };
    let text_after_the_magnifier = |geometry: SearchFieldGeometry, case: &str| {
        assert!(
            (geometry.text.left() - (geometry.magnifier.right() + 8.0)).abs() <= 0.5,
            "{case}: {geometry:?}"
        );
    };

    // The empty field, focused as the page opens: the magnifier and the hint.
    assert!(harness.get_by_role(Role::TextInput).is_focused());
    let focused = harness.state().search_field_geometry().unwrap();
    at_the_left(focused, "empty, focused");
    text_after_the_magnifier(focused, "empty, focused");
    assert!(
        focused.text.width() > 100.0,
        "the hint's own width: {focused:?}"
    );

    // The empty field without the focus: laid out the same.
    let field = focused.field;
    click_at(
        &mut harness,
        egui::pos2(field.center().x, field.bottom() + 400.0),
    );
    harness.run_ok();
    assert!(!harness.get_by_role(Role::TextInput).is_focused());
    let unfocused = harness.state().search_field_geometry().unwrap();
    at_the_left(unfocused, "empty");
    text_after_the_magnifier(unfocused, "empty");
    assert_eq!(unfocused, focused, "the focus moves nothing");
    click_at(&mut harness, focused.magnifier.center());
    harness.run_ok();
    assert!(harness.get_by_role(Role::TextInput).is_focused());

    // A short text and a longer one: the same place as the hint.
    type_into_search(&mut harness, "night");
    assert_eq!(harness.state().search_text(), "night");
    let short = harness.state().search_field_geometry().unwrap();
    at_the_left(short, "short");
    text_after_the_magnifier(short, "short");
    assert!(short.text.width() < focused.text.width());
    assert_eq!(short.magnifier, focused.magnifier);
    assert!((short.text.left() - focused.text.left()).abs() <= 0.5);
    type_into_search(&mut harness, "nightfall harbour");
    let longer = harness.state().search_field_geometry().unwrap();
    at_the_left(longer, "longer");
    text_after_the_magnifier(longer, "longer");
    assert_eq!(longer.magnifier, focused.magnifier);

    // Too long to fit: the magnifier in the same place, and the text area one gap after it.
    type_into_search(&mut harness, &"a very long search text ".repeat(12));
    let long = harness.state().search_field_geometry().unwrap();
    at_the_left(long, "long");
    assert_eq!(long.magnifier, focused.magnifier);
    let edit = harness.get_by_role(Role::TextInput).rect();
    // The text is wider than its area, and egui scrolls it to show the caret at its end: its
    // start is hidden left of the area and its end is at the area's right side.
    assert!(
        long.text.width() > edit.width() + 100.0,
        "the text is wider than its area: {edit:?} {long:?}"
    );
    assert!(
        long.text.left() < edit.left() - 100.0,
        "the text's start is scrolled out on the left: {edit:?} {long:?}"
    );
    assert!(
        long.text.right() <= edit.right() + 1.0 && long.text.right() >= edit.right() - 12.0,
        "the text's end is at the area's right side: {edit:?} {long:?}"
    );
    assert!(
        (edit.left() - (long.magnifier.right() + 8.0)).abs() <= 0.5,
        "the text area starts one gap after the magnifier: {edit:?} {long:?}"
    );
    assert!(
        edit.right() <= long.field.right() - 34.0,
        "clear of the cross"
    );

    // Emptied again: back to the hint, in the same place.
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness.key_press(Key::Backspace);
    harness.run_ok();
    harness.step();
    harness.run_ok();
    assert_eq!(harness.state().search_text(), "");
    assert_eq!(harness.state().search_field_geometry().unwrap(), focused);
}

#[test]
fn a_click_anywhere_on_the_search_field_focuses_it_and_a_click_in_the_text_places_the_caret() {
    let (_fixture, mut harness, _log) = loaded();
    open_search(&mut harness);
    let focused =
        |harness: &Harness<'_, PlayerApp>| harness.get_by_role(Role::TextInput).is_focused();
    assert!(focused(&harness), "the page opens with the field focused");
    let geometry = harness.state().search_field_geometry().unwrap();
    let away = egui::pos2(geometry.field.center().x, geometry.field.bottom() + 400.0);
    let y = geometry.field.center().y;
    for (place, pos) in [
        ("the magnifier", geometry.magnifier.center()),
        ("the far left", egui::pos2(geometry.field.left() + 8.0, y)),
        ("the far right", egui::pos2(geometry.field.right() - 8.0, y)),
        (
            "the room left of the magnifier",
            egui::pos2(geometry.magnifier.left() - 4.0, y),
        ),
        (
            "the gap between the magnifier and the hint",
            egui::pos2(geometry.magnifier.right() + 5.0, y),
        ),
    ] {
        click_at(&mut harness, away);
        harness.run_ok();
        assert!(
            !focused(&harness),
            "a click away from the field unfocuses it"
        );
        click_at(&mut harness, pos);
        harness.run_ok();
        assert!(focused(&harness), "a click on {place} focuses the field");
        // Typing afterwards lands in the field; then it is emptied for the next place.
        harness.event(egui::Event::Text("q".to_owned()));
        harness.run_ok();
        assert_eq!(
            harness.state().search_text(),
            "q",
            "typing after a click on {place}"
        );
        harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
        harness.key_press(Key::Backspace);
        harness.run_ok();
        harness.step();
        harness.run_ok();
        assert_eq!(harness.state().search_text(), "", "emptied after {place}");
        assert_eq!(
            harness.state().search_field_geometry().unwrap(),
            geometry,
            "the empty field is laid out as before"
        );
    }

    // A click inside typed text places the caret there; typing inserts at that place.
    type_into_search(&mut harness, "night");
    let text = harness.state().search_field_geometry().unwrap().text;
    click_at(
        &mut harness,
        egui::pos2(text.left() + text.width() * 0.4, y),
    );
    harness.run_ok();
    assert!(focused(&harness));
    harness.event(egui::Event::Text("X".to_owned()));
    harness.run_ok();
    let typed = harness.state().search_text().to_owned();
    assert_eq!(typed.replace('X', ""), "night", "{typed}");
    assert!(
        !typed.starts_with('X') && !typed.ends_with('X'),
        "inserted inside the text, where it was clicked: {typed}"
    );

    // With eight letters of one width, a click a quarter of a letter after the third one puts
    // the caret exactly between the third and the fourth.
    type_into_search(&mut harness, "mmmmmmmm");
    let text = harness.state().search_field_geometry().unwrap().text;
    let letter = text.width() / 8.0;
    click_at(&mut harness, egui::pos2(text.left() + letter * 3.25, y));
    harness.run_ok();
    assert!(focused(&harness));
    harness.event(egui::Event::Text("X".to_owned()));
    harness.run_ok();
    assert_eq!(harness.state().search_text(), "mmmXmmmmm");
}

#[test]
fn ctrl_f_opens_the_search_page_and_focuses_the_field() {
    let (_fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Albums");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.run_ok();
    harness.step();
    assert_eq!(harness.state().page(), &Page::Search);
    assert!(harness.get_by_role(Role::TextInput).is_focused());
    // Escape goes back to the page Ctrl+F was pressed on, as from any page.
    harness.key_press(Key::Escape);
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Albums);
    assert!(!harness.get_by_role(Role::TextInput).is_focused());
}

#[test]
fn leaving_the_search_empties_its_field_but_opening_a_result_does_not() {
    let (_fixture, mut harness, _log) = loaded();
    search_for(&mut harness, "aurora");
    button(&harness, "Northern Lights").click();
    harness.run_ok();
    assert_eq!(harness.state().search_text(), "aurora");
    press_mouse_back(&mut harness);
    assert_eq!(harness.state().page(), &Page::Search);
    press_mouse_back(&mut harness);
    assert_eq!(harness.state().page(), &Page::Home);
    assert_eq!(harness.state().search_text(), "");
    search_for(&mut harness, "aurora");
    open_page(&mut harness, "Artists");
    assert_eq!(harness.state().search_text(), "");
}

#[test]
fn every_track_row_has_its_more_button_without_hovering() {
    let (_fixture, mut harness, _log) = loaded();
    // Move the pointer out of the window: nothing is hovered.
    harness.hover_at(egui::pos2(1279.0, 400.0));
    harness.run_ok();
    // Home: the tracks shelf.
    for title in ["Neon Rain", "Slow Dance", "Taxi Lights"] {
        button(&harness, &format!("More options for {title}"));
    }
    // An album page.
    open_page(&mut harness, "Albums");
    button(&harness, "Northern Lights").click();
    harness.run_ok();
    harness.hover_at(egui::pos2(1279.0, 400.0));
    harness.run_ok();
    for title in [
        "Polar Night",
        "Glass Harbour",
        "Snowfield",
        "Lanterns",
        "Afterglow",
    ] {
        button(&harness, &format!("More options for {title}"));
    }
    // The tracks table.
    open_page(&mut harness, "Tracks");
    button(&harness, "More options for Voice Memo");
    // An artist page (tracks without an album).
    open_page(&mut harness, "Artists");
    button(&harness, "Aurora Fields").click();
    harness.run_ok();
    button(&harness, "More options for Demo Take 3");
}

#[test]
fn flacora_opens_all_its_sections_in_the_rustmusic_window() {
    let (_fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Flacora");
    assert_eq!(harness.state().page(), &Page::Flacora);
    wait_for(&mut harness, "Flacora's extensions and history", |app| {
        app.flacora().app.loaded
    });
    for section in ["Downloads", "Catalog", "Library", "Extensions", "Settings"] {
        // The sidebar has a Settings button too.
        press_on_page(&mut harness, section);
        assert_eq!(harness.state().page(), &Page::Flacora);
        assert_eq!(harness.state().flacora().section().label(), section);
    }
    harness.get_by_label("Use RustMusic's Music Folder");
    button(&harness, "Extensions").click();
    harness.run_ok();
    harness
        .get_by_label("No extensions installed. Choose Install Extension or drop a .fext package.");
}

#[test]
fn flacora_works_before_choosing_a_music_folder() {
    let fixture = fixture();
    let (output, _log) = FakeOutput::with_log();
    let mut harness = make_harness(&fixture, output);
    button(&harness, "Flacora").click();
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Flacora);
    wait_for(&mut harness, "Flacora's initial load", |app| {
        app.flacora().app.loaded
    });
    harness.get_by_label(
        "Paste track or collection links. Flacora's installed extensions handle the rest.",
    );
}

/// Flacora's page on the sample state of [`common::fill_flacora`]: extensions, a queue with a
/// job in every state, a history and a catalog result.
fn flacora_filled() -> (Fixture, Harness<'static, PlayerApp>) {
    let (fixture, mut harness, _log) = loaded();
    wait_for(&mut harness, "Flacora's extensions and history", |app| {
        app.flacora().app.loaded
    });
    let downloads = fixture._work.path().join("downloads");
    common::fill_flacora(&mut harness.state_mut().flacora_mut().app, &downloads);
    open_page(&mut harness, "Flacora");
    (fixture, harness)
}

/// Clicks the button named `label` and lets the interface settle.
fn press(harness: &mut Harness<'_, PlayerApp>, label: &str) {
    button(harness, label).click();
    harness.run_ok();
}

#[test]
fn flacora_says_that_a_vpn_may_be_why_downloads_fail() {
    let hint = |harness: &Harness<'_, PlayerApp>| {
        harness
            .query_by_label_contains("If you use a VPN, try without it")
            .is_some()
    };
    let (_fixture, mut harness) = flacora_filled();
    assert!(hint(&harness));
    press(&mut harness, "Clear Finished");
    assert!(!hint(&harness), "nothing failed any more");
}

#[test]
fn flacora_queue_rows_act_through_their_buttons_and_menus() {
    use flacora::jobs::Status as JobStatus;
    let (_fixture, mut harness) = flacora_filled();
    let status = |harness: &Harness<'_, PlayerApp>, id: u64| {
        let jobs = &harness.state().flacora().app.jobs;
        jobs.iter()
            .find(|job| job.id == id)
            .map(|job| job.status.clone())
    };
    // The button of a waiting job cancels it; its menu then removes it from the queue.
    assert_eq!(status(&harness, 3), Some(JobStatus::Queued));
    press(&mut harness, "Cancel Neon Rain");
    assert_eq!(status(&harness, 3), Some(JobStatus::Cancelled));
    press(&mut harness, "More options for Neon Rain");
    press(&mut harness, "Remove from Queue");
    assert_eq!(status(&harness, 3), None);

    // A job's log opens under its row.
    press(&mut harness, "More options for Polar Night");
    press(&mut harness, "Show Log");
    harness.get_by_label("Nothing in the log yet.");

    // The filters keep the jobs in one state.
    press(&mut harness, "Failed");
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Polar Night")
            .is_none()
    );
    button(&harness, "Slow Dance");
    press(&mut harness, "All");

    // Clearing the finished jobs says so in a notice, which takes it back.
    press(&mut harness, "Clear Finished");
    let ids = |harness: &Harness<'_, PlayerApp>| -> Vec<u64> {
        let jobs = &harness.state().flacora().app.jobs;
        jobs.iter().map(|job| job.id).collect()
    };
    assert_eq!(ids(&harness), [1, 2, 4]);
    harness.get_by_label("Cleared 3 finished jobs");
    press(&mut harness, "Undo");
    assert_eq!(ids(&harness), [1, 2, 4, 5, 6, 7]);
}

#[test]
fn flacora_history_rows_sort_filter_play_and_remove() {
    let (_fixture, mut harness) = flacora_filled();
    // The newest download is a real file of the music folder: it can be played.
    let track = harness.state().library().unwrap().library.tracks[0].clone();
    harness.state_mut().flacora_mut().app.history[0].files = vec![track.path.to_string()];
    press(&mut harness, "Library");
    harness.get_by_label("8 downloads");

    press(&mut harness, "Play Golden Hour");
    let playing = harness.state().playback().current().unwrap();
    assert_eq!(playing.path, track.path);

    harness
        .get_by_role_and_label(Role::ComboBox, "Sort the downloads")
        .click();
    harness.run_ok();
    press(&mut harness, "By Title");
    assert_eq!(
        harness.state().flacora().app.library_sort,
        flacora::app::LibrarySort::Title
    );

    // The downloads of one service.
    press(&mut harness, "Qobuz");
    harness.get_by_label("2 downloads");
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Golden Hour")
            .is_none()
    );

    // Removing a download from the history can be taken back from the notice.
    press(&mut harness, "More options for Last Call");
    press(&mut harness, "Remove from History");
    assert_eq!(harness.state().flacora().app.history.len(), 7);
    harness.get_by_label("1 download");
    press(&mut harness, "Undo");
    assert_eq!(harness.state().flacora().app.history.len(), 8);
}

#[test]
fn flacora_catalog_rows_select_tracks() {
    let (_fixture, mut harness) = flacora_filled();
    press(&mut harness, "Catalog");
    let selected =
        |harness: &Harness<'_, PlayerApp>| harness.state().flacora().app.catalog.selected.len();
    assert_eq!(selected(&harness), 2);
    button(&harness, "To Downloads (2)");
    // A click on a selected track takes it out of the selection.
    press(&mut harness, "Night Bus");
    assert_eq!(selected(&harness), 1);
    button(&harness, "To Downloads (1)");
    press(&mut harness, "Night Bus");
    assert_eq!(selected(&harness), 2);
    press(&mut harness, "Clear Selection");
    assert_eq!(selected(&harness), 0);
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Clear Selection")
            .is_none()
    );
    // Every track of the result at once.
    press(&mut harness, "Select All Tracks");
    assert_eq!(selected(&harness), 3);
    button(&harness, "To Downloads (3)");
    press(&mut harness, "Clear Selection");
}

#[test]
fn flacora_catalog_results_are_filtered_by_kind_and_albums_download_whole() {
    let (_fixture, mut harness) = flacora_filled();
    press(&mut harness, "Catalog");
    let rows = |harness: &Harness<'_, PlayerApp>, label: &str| {
        harness
            .query_all_by_role_and_label(Role::Button, label)
            .count()
    };
    // The result has tracks, albums and an artist; a track and an album share a name.
    assert_eq!(rows(&harness, "Polar Night"), 1);
    assert_eq!(rows(&harness, "Night Shift"), 2);
    assert_eq!(rows(&harness, "Nightfall Collective"), 1);

    // Only the albums (the sidebar has an Albums button too).
    press_on_page(&mut harness, "Albums");
    assert_eq!(rows(&harness, "Polar Night"), 0);
    assert_eq!(rows(&harness, "Night Shift"), 1);
    assert_eq!(rows(&harness, "Northern Lights"), 1);
    assert_eq!(rows(&harness, "Nightfall Collective"), 0);
    // Tracks are what can be selected: nothing to select among albums.
    assert_eq!(rows(&harness, "Select All Tracks"), 0);

    // An album's button asks the catalog for its tracks, to download them all. The catalog
    // of the tests has no program to run, and says so.
    press(&mut harness, "Download all of Northern Lights");
    assert_eq!(
        harness.state().flacora().app.catalog.error.as_deref(),
        Some("The catalog extension has no build for this computer.")
    );
    assert_eq!(harness.state().flacora().app.jobs.len(), 7);

    // An artist has no such button; all kinds again.
    press(&mut harness, "All");
    assert_eq!(rows(&harness, "Polar Night"), 1);
    assert_eq!(rows(&harness, "Download all of Nightfall Collective"), 0);
    assert_eq!(rows(&harness, "Download all of Night Shift"), 1);
    assert_eq!(rows(&harness, "Download Night Shift now"), 1);
}

#[test]
fn flacora_extensions_show_their_options_and_confirm_removal() {
    use flacora::app::ConfirmAction;
    let (_fixture, mut harness) = flacora_filled();
    press(&mut harness, "Extensions");
    // Why an extension does not work, in its row.
    harness.get_by_label("The site answered with HTTP 503.");

    // The best quality is the choice until the user makes another.
    let quality = |harness: &Harness<'_, PlayerApp>| {
        let settings = &harness.state().flacora().app.settings;
        settings.options.get("lucida/quality").cloned()
    };
    assert_eq!(quality(&harness).as_deref(), Some("hires"));

    // The options of an extension open under its row.
    press(&mut harness, "More options for Lucida");
    press(&mut harness, "Show Options");
    harness
        .get_by_role_and_label(Role::ComboBox, "Quality")
        .click();
    harness.run_ok();
    press(&mut harness, "CD FLAC (16-bit)");
    let settings = &harness.state().flacora().app.settings;
    assert_eq!(
        settings.options.get("lucida/quality").map(String::as_str),
        Some("cd")
    );

    // Removing asks first, in the row itself.
    press(&mut harness, "More options for Squigly");
    press(&mut harness, "Remove…");
    assert_eq!(
        harness.state().flacora().app.confirm_action,
        Some(ConfirmAction::RemoveExtension("squigly".to_owned()))
    );
    button(&harness, "Remove");
    press(&mut harness, "Cancel");
    assert_eq!(harness.state().flacora().app.confirm_action, None);
}

#[test]
fn flacora_settings_choose_the_file_names() {
    let (_fixture, mut harness) = flacora_filled();
    press_on_page(&mut harness, "Settings");
    harness
        .get_by_role_and_label(Role::ComboBox, "File Name")
        .click();
    harness.run_ok();
    press(&mut harness, "Artist - Title");
    let layout = harness.state().flacora().app.settings.layout;
    assert_eq!(layout.filename, flacora::output::Filename::ArtistTitle);

    // Two extensions download from Tidal: one of them can be the default.
    harness
        .get_by_role_and_label(Role::ComboBox, "Tidal")
        .click();
    harness.run_ok();
    press(&mut harness, "Squigly");
    let settings = &harness.state().flacora().app.settings;
    assert_eq!(
        settings.preferred.get("tidal").map(String::as_str),
        Some("squigly")
    );

    // Further down the page, under the floating player until it is scrolled to.
    button(&harness, "3").scroll_to_me();
    harness.run_ok();
    press(&mut harness, "3");
    assert_eq!(
        harness.state().flacora().app.settings.max_concurrent_jobs,
        3
    );
}

#[test]
fn the_tracks_table_sorts_by_a_clicked_column() {
    let (fixture, mut harness, _log) = loaded();
    button(&harness, "Tracks").click();
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Tracks);
    assert_eq!(harness.state().track_sort().column, TrackColumn::Artist);
    button(&harness, "Sort by title").click();
    harness.run_ok();
    assert_eq!(harness.state().track_sort().column, TrackColumn::Title);
    assert!(harness.state().track_sort().ascending);
    button(&harness, "Sort by title").click();
    harness.run_ok();
    assert!(!harness.state().track_sort().ascending);
    button(&harness, "Sort by duration").click();
    harness.run_ok();
    assert_eq!(harness.state().track_sort().column, TrackColumn::Duration);
    assert!(fixture.tracks > 20);
}

#[test]
fn the_artists_view_lists_artists_and_opens_their_page() {
    let (_fixture, mut harness, _log) = loaded();
    button(&harness, "Artists").click();
    harness.run_ok();
    button(&harness, "Aurora Fields").click();
    harness.run_ok();
    assert!(matches!(harness.state().page(), Page::Artist(_)));
    button(&harness, "Play all");
    harness.get_by_label("Tracks without an album");
    button(&harness, "Demo Take 3");
    button(&harness, "Northern Lights");
}

#[test]
fn settings_switches_are_remembered() {
    let (fixture, mut harness, _log) = loaded();
    button(&harness, "Settings").click();
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Settings);
    harness.get_by_label("Online extras");
    harness
        .get_by_role_and_label(Role::CheckBox, "Find missing album covers online")
        .click();
    harness.run_ok();
    assert!(
        harness.state().settings().online,
        "the test settings had it off"
    );
    // The Appearance section is below the fold of the settings page.
    harness.get_by_label("Light").scroll_to_me();
    harness.run_ok();
    harness.get_by_label("Light").click();
    harness.run_ok();
    assert_eq!(harness.state().settings().theme, Theme::Light);
    let (saved, _) = Settings::load(fixture.paths.settings_file.as_ref().unwrap());
    assert!(saved.online);
    assert_eq!(saved.theme, Theme::Light);
    harness.get_by_label(&format!("RustMusic {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn a_missing_folder_leads_back_to_the_welcome_screen() {
    let fixture = fixture();
    write_settings(&fixture.paths, Some(&fixture.music.join("gone")));
    let (output, _log) = FakeOutput::with_log();
    let mut harness = make_harness(&fixture, output);
    wait_for(&mut harness, "the scan to fail", |app| !app.is_scanning());
    harness.get_by_label("Welcome to RustMusic");
    harness.get_by_label_contains("cannot be found");
    button(&harness, "Choose music folder…");
}

#[test]
fn without_an_audio_device_the_player_says_so() {
    let fixture = fixture();
    write_settings(&fixture.paths, Some(&fixture.music));
    let (mut output, log) = FakeOutput::with_log();
    output.available = false;
    let mut harness = make_harness(&fixture, output);
    wait_for(&mut harness, "the library", |app| {
        app.library().is_some() && !app.is_scanning()
    });
    harness.get_by_label("No audio device found");
    open_page(&mut harness, "Albums");
    button(&harness, "Play Northern Lights").click();
    harness.run_ok();
    assert_eq!(harness.state().playback().status(), Status::Stopped);
    assert!(calls(&log).is_empty());
    assert!(
        harness
            .state()
            .notices()
            .iter()
            .any(|notice| notice.contains("No audio device"))
    );
}

#[test]
fn unreadable_files_are_counted_quietly() {
    let (_fixture, mut harness, _log) = loaded();
    assert_eq!(harness.state().library().unwrap().skipped.len(), 1);
    harness.get_by_label("1 file could not be read").click();
    harness.run_ok();
    harness.get_by_label_contains("They are left out of the library");
    harness.get_by_label_contains("damaged download.mp3");
}

/// Opens the licences from the settings' About group.
fn open_licences(harness: &mut Harness<'_, PlayerApp>) {
    harness
        .get_by_role_and_label(Role::Link, "Licences")
        .scroll_to_me();
    harness.run_ok();
    harness
        .get_by_role_and_label(Role::Link, "Licences")
        .click();
    harness.run_ok();
    harness.step();
    harness.run_ok();
}

#[test]
fn the_settings_show_the_licences_of_rustmusic_and_its_font() {
    let (_fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Settings");
    assert!(
        harness
            .query_by_label_contains("SIL OPEN FONT LICENSE")
            .is_none()
    );
    assert_eq!(harness.state().licences_geometry(), None);
    open_licences(&mut harness);
    harness.get_by_label("Inter, the interface font");
    harness.get_by_label_contains("Copyright (c) 2023-2026 LilVoxa");
    harness.get_by_label_contains("SIL OPEN FONT LICENSE Version 1.1");

    // In the middle of the player's window, about 640 points wide and 70% of its height.
    let (licences, window) = harness.state().licences_geometry().unwrap();
    assert!(
        (licences.center().x - window.center().x).abs() <= 1.0
            && (licences.center().y - window.center().y).abs() <= 1.0,
        "centred: {licences:?} in {window:?}"
    );
    assert!(
        (licences.width() - 640.0).abs() <= 4.0,
        "640 wide: {licences:?}"
    );
    assert!(
        (licences.height() - window.height() * 0.7).abs() <= 4.0,
        "70% of the height: {licences:?} in {window:?}"
    );

    // Escape closes it, and only it: the settings stay open.
    harness.key_press(Key::Escape);
    harness.run_ok();
    assert_eq!(harness.state().licences_geometry(), None);
    assert!(
        harness
            .query_by_label("Inter, the interface font")
            .is_none()
    );
    assert_eq!(harness.state().page(), &Page::Settings);

    // The cross closes it.
    open_licences(&mut harness);
    assert!(harness.state().licences_geometry().is_some());
    button(&harness, "Close the licences").click();
    harness.run_ok();
    assert_eq!(harness.state().licences_geometry(), None);

    // A click outside it closes it, without reaching what is under the click.
    open_licences(&mut harness);
    let (licences, window) = harness.state().licences_geometry().unwrap();
    click_at(
        &mut harness,
        egui::pos2(
            licences.center().x,
            (licences.bottom() + window.bottom()) / 2.0,
        ),
    );
    harness.run_ok();
    assert_eq!(harness.state().licences_geometry(), None);
    assert_eq!(harness.state().page(), &Page::Settings);
    // A click inside it does not.
    open_licences(&mut harness);
    let (licences, _) = harness.state().licences_geometry().unwrap();
    click_at(&mut harness, licences.center());
    harness.run_ok();
    assert!(harness.state().licences_geometry().is_some());
}

#[test]
fn home_shows_what_was_added_last_first() {
    let (_fixture, mut harness, _log) = loaded();
    assert_eq!(harness.state().page(), &Page::Home);
    harness.get_by_role_and_label(Role::Label, "Home");
    // The album shelf: the newest album on the left.
    let lefts: Vec<f32> = fixture::RECENTLY_ADDED
        .iter()
        .map(|name| button(&harness, name).rect().left())
        .collect();
    assert!(lefts.windows(2).all(|pair| pair[0] < pair[1]), "{lefts:?}");
    // The tracks shelf starts with the newest track; the artists shelf with the artist of the
    // newest album.
    button(&harness, "Neon Rain");
    let first_track = button(&harness, "Neon Rain").rect();
    let second_track = button(&harness, "Slow Dance").rect();
    assert!(
        first_track.top() < second_track.top(),
        "filled column by column"
    );
    button(&harness, "The Velvet Hours");
    // Nothing older than the shelves show.
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Demo Take 3")
            .is_none()
    );

    // Enter on a selected shelf track plays the recent tracks from it.
    button(&harness, "Slow Dance").click();
    harness.run_ok();
    harness.key_press(Key::Enter);
    harness.run_ok();
    let app = harness.state();
    assert_eq!(app.playback().current().unwrap().title, "Slow Dance");
    assert_eq!(
        upcoming(&harness).first().map(String::as_str),
        Some("Taxi Lights")
    );
    // Paused: once it has been heard for a moment, the home page gets a shelf of what was
    // played, and everything below it moves.
    harness.key_press(Key::Space);
    harness.run_ok();

    // The artists shelf is further down: scrolled to the end, it clears the floating player.
    for _ in 0..6 {
        button(&harness, "Show all artists").scroll_down();
        harness.run_ok();
    }
    let artist = button(&harness, "The Velvet Hours").rect();
    let player_top = 800.0 - rustmusic_player::bar::PILL_SPACE;
    assert!(artist.bottom() < player_top, "{artist:?}");
    // An artist opens their page; the headings open the full pages.
    button(&harness, "The Velvet Hours").click();
    harness.run_ok();
    assert!(matches!(harness.state().page(), Page::Artist(_)));
    open_page(&mut harness, "Home");
    button(&harness, "Show all tracks").click();
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Tracks);
    button(&harness, "Back").click();
    harness.run_ok();
    for _ in 0..6 {
        button(&harness, "Show all tracks").scroll_up();
        harness.run_ok();
    }
    button(&harness, "Show all recently added albums").click();
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::RecentlyAdded);
}

#[test]
fn recently_added_lists_the_newest_albums_first() {
    let (_fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Recently Added");
    assert_eq!(harness.state().page(), &Page::RecentlyAdded);
    harness.get_by_role_and_label(Role::Label, "Recently Added");
    let rects: Vec<egui::Rect> = fixture::RECENTLY_ADDED
        .iter()
        .map(|name| button(&harness, name).rect())
        .collect();
    for pair in rects.windows(2) {
        assert!(pair[0].left() < pair[1].left(), "{rects:?}");
        assert!((pair[0].top() - pair[1].top()).abs() < 1.0, "{rects:?}");
    }
    // The albums page keeps its own order (by artist).
    open_page(&mut harness, "Albums");
    let desert = button(&harness, "Desert Bloom").rect();
    let midnight = button(&harness, "Midnight Avenue").rect();
    assert!(desert.left() < midnight.left() || desert.top() < midnight.top());
}

#[test]
fn the_more_menu_plays_next_and_adds_to_the_queue() {
    let (_fixture, mut harness, log) = loaded();
    open_page(&mut harness, "Albums");
    button(&harness, "Northern Lights").click();
    harness.run_ok();
    button(&harness, "Play album").click();
    harness.run_ok();
    assert_eq!(calls(&log), ["start 01.wav"]);
    assert_eq!(
        upcoming(&harness),
        ["Glass Harbour", "Snowfield", "Lanterns", "Afterglow"]
    );

    button(&harness, "More options for Lanterns").click();
    harness.run_ok();
    button(&harness, "Play Next").click();
    harness.run_ok();
    assert_eq!(
        upcoming(&harness),
        [
            "Lanterns",
            "Glass Harbour",
            "Snowfield",
            "Lanterns",
            "Afterglow"
        ]
    );
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Play Next")
            .is_none(),
        "closed"
    );
    assert!(
        harness
            .state()
            .notices()
            .iter()
            .any(|notice| notice.contains("will play next"))
    );

    // A right click on a row opens the same menu.
    button(&harness, "Glass Harbour").click_secondary();
    harness.run_ok();
    button(&harness, "Add to Queue").click();
    harness.run_ok();
    assert_eq!(
        upcoming(&harness).last().map(String::as_str),
        Some("Glass Harbour")
    );
    assert_eq!(upcoming(&harness).len(), 6);
    assert_eq!(
        calls(&log),
        Vec::<String>::new(),
        "playback was not interrupted"
    );

    // Next plays the track queued next.
    button(&harness, "Next").click();
    harness.run_ok();
    assert_eq!(calls(&log), ["start 04.wav"]);
    button(&harness, "Now playing: Lanterns by Aurora Fields");

    // The menu leads to the artist.
    button(&harness, "More options for Snowfield").click();
    harness.run_ok();
    button(&harness, "Go to Artist").click();
    harness.run_ok();
    assert!(matches!(harness.state().page(), Page::Artist(_)));
}

#[test]
fn the_artist_and_the_album_of_the_playing_track_are_links() {
    let (_fixture, mut harness, log) = loaded();
    open_page(&mut harness, "Albums");
    button(&harness, "Northern Lights").click();
    harness.run_ok();
    button(&harness, "Play album").click();
    harness.run_ok();
    open_page(&mut harness, "Home");
    let link = |harness: &Harness<'_, PlayerApp>, label: &str| {
        harness.query_by_role_and_label(Role::Link, label).is_some()
    };
    assert!(link(&harness, "Artist: Aurora Fields"));
    assert!(link(&harness, "Album: Northern Lights"));

    // The artist opens the artist's page, and only that.
    harness
        .get_by_role_and_label(Role::Link, "Artist: Aurora Fields")
        .click();
    harness.run_ok();
    let app = harness.state();
    let Page::Artist(id) = app.page() else {
        panic!("{:?}", app.page());
    };
    assert_eq!(
        app.library_view().unwrap().artist(id).unwrap().name,
        "Aurora Fields"
    );

    // The album opens the album's page.
    harness
        .get_by_role_and_label(Role::Link, "Album: Northern Lights")
        .click();
    harness.run_ok();
    let app = harness.state();
    let Page::Album(id) = app.page() else {
        panic!("{:?}", app.page());
    };
    assert_eq!(
        app.library_view().unwrap().album(id).unwrap().name,
        "Northern Lights"
    );
    // The rest of the middle still opens the album.
    button(&harness, "Now playing: Polar Night by Aurora Fields");

    // A track without an album: the artist alone, no album link.
    open_page(&mut harness, "Tracks");
    button(&harness, "More options for Voice Memo").click();
    harness.run_ok();
    button(&harness, "Play").click();
    harness.run_ok();
    assert!(calls(&log).contains(&"start Voice Memo.wav".to_owned()));
    button(&harness, "Now playing: Voice Memo by Lena Marlowe");
    assert!(link(&harness, "Artist: Lena Marlowe"));
    assert!(
        harness.query_by_label_contains("Album: ").is_none(),
        "no album link"
    );
}

/// Presses and releases the main mouse button at `pos`, without moving between the two.
fn click_at(harness: &mut Harness<'_, PlayerApp>, pos: egui::Pos2) {
    harness.hover_at(pos);
    harness.step();
    harness.drag_at(pos);
    harness.step();
    harness.drop_at(pos);
    harness.run_ok();
}

#[test]
fn the_names_in_the_player_win_over_the_seek_line_over_their_whole_height() {
    let (_fixture, mut harness, log) = loaded();
    play_northern_lights(&mut harness);
    open_page(&mut harness, "Home");
    calls(&log);
    let link = |harness: &Harness<'_, PlayerApp>, label: &str| {
        harness.get_by_role_and_label(Role::Link, label).rect()
    };
    let seek = harness.get_by_role_and_label(Role::Slider, "Seek").rect();
    // The line is drawn 5.5 points above the bottom of its hit area.
    let line_y = seek.bottom() - 5.5;
    let artist = link(&harness, "Artist: Aurora Fields");
    let low = egui::pos2(artist.center().x, artist.bottom() - 1.0);
    assert!(
        seek.contains(low),
        "the lower part of the name is in the seek line's area"
    );
    let position = harness.state().playback().position();

    // The lower part of the artist's name: the link's hover, not the seek line's.
    assert_eq!(cursor_at(&mut harness, low), HAND);
    assert_eq!(
        harness.state().hovered_player_link(),
        Some("Artist: Aurora Fields")
    );
    assert!(!harness.state().seek_line_active());
    // A click there opens the artist's page and does not seek.
    click_at(&mut harness, low);
    let app = harness.state();
    let Page::Artist(id) = app.page() else {
        panic!("{:?}", app.page());
    };
    assert_eq!(
        app.library_view().unwrap().artist(id).unwrap().name,
        "Aurora Fields"
    );
    assert!(calls(&log).iter().all(|call| !call.starts_with("seek")));
    assert_eq!(harness.state().playback().position(), position);

    // The same for the album's name.
    let album = link(&harness, "Album: Northern Lights");
    let low = egui::pos2(album.center().x, album.bottom() - 1.0);
    assert!(seek.contains(low));
    assert_eq!(cursor_at(&mut harness, low), HAND);
    assert_eq!(
        harness.state().hovered_player_link(),
        Some("Album: Northern Lights")
    );
    assert!(!harness.state().seek_line_active());
    click_at(&mut harness, low);
    let app = harness.state();
    let Page::Album(id) = app.page() else {
        panic!("{:?}", app.page());
    };
    assert_eq!(
        app.library_view().unwrap().album(id).unwrap().name,
        "Northern Lights"
    );
    assert!(calls(&log).iter().all(|call| !call.starts_with("seek")));
    assert_eq!(harness.state().playback().position(), position);

    // The line itself, under the artist's name, still seeks and opens nothing.
    open_page(&mut harness, "Home");
    let artist = link(&harness, "Artist: Aurora Fields");
    let on_line = egui::pos2(artist.center().x, line_y);
    assert!(!artist.contains(on_line) && seek.contains(on_line));
    assert_eq!(cursor_at(&mut harness, on_line), HAND);
    assert!(harness.state().seek_line_active());
    assert_eq!(harness.state().hovered_player_link(), None);
    click_at(&mut harness, on_line);
    assert_eq!(harness.state().page(), &Page::Home);
    assert!(
        calls(&log).iter().any(|call| call.starts_with("seek")),
        "the click on the line seeks"
    );
}

#[test]
fn play_next_with_an_empty_queue_plays_at_once() {
    let (_fixture, mut harness, log) = loaded();
    open_page(&mut harness, "Tracks");
    button(&harness, "More options for Voice Memo").click();
    harness.run_ok();
    button(&harness, "Play Next").click();
    harness.run_ok();
    assert_eq!(calls(&log), ["start Voice Memo.wav"]);
    assert_eq!(harness.state().playback().status(), Status::Playing);
    assert!(upcoming(&harness).is_empty());

    // A track without an album has no "Go to Album"; Escape closes the menu without leaving
    // the page.
    button(&harness, "More options for Demo Take 3").click();
    harness.run_ok();
    button(&harness, "Go to Artist");
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Go to Album")
            .is_none()
    );
    harness.key_press(Key::Escape);
    harness.run_ok();
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Go to Artist")
            .is_none()
    );
    assert_eq!(harness.state().page(), &Page::Tracks);
}

#[test]
fn the_track_menu_shows_the_file_or_says_that_it_is_gone() {
    use rustmusic_player::pages::SHOW_FILE;
    let (_fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Tracks");
    // Without its file, so that the test opens no window of the system.
    let tracks = &harness.state().library().unwrap().library.tracks;
    let memo = tracks.iter().find(|track| track.title == "Voice Memo");
    let path = PathBuf::from(&memo.unwrap().path);
    std::fs::remove_file(&path).unwrap();
    button(&harness, "More options for Voice Memo").click();
    harness.run_ok();
    button(&harness, SHOW_FILE).click();
    harness.run_ok();
    let notices = harness.state().notices();
    assert!(
        notices
            .iter()
            .any(|notice| notice.starts_with("File not found")),
        "{notices:?}"
    );
}

#[test]
fn the_floating_player_seeks_mutes_and_opens_the_album() {
    let (_fixture, mut harness, log) = loaded();
    open_page(&mut harness, "Albums");
    button(&harness, "Play Northern Lights").click();
    harness.run_ok();
    assert_eq!(calls(&log), ["start 01.wav"]);
    open_page(&mut harness, "Home");

    // A click on the line seeks.
    harness.get_by_role_and_label(Role::Slider, "Seek").click();
    harness.run_ok();
    let seeks = calls(&log);
    assert_eq!(seeks.len(), 1, "{seeks:?}");
    assert!(seeks[0].starts_with("seek "), "{seeks:?}");

    // Mute and unmute.
    button(&harness, "Mute").click();
    harness.run_ok();
    assert!(harness.state().playback().muted());
    button(&harness, "Unmute").click();
    harness.run_ok();
    assert!(!harness.state().playback().muted());
    harness.get_by_role_and_label(Role::Slider, "Volume");

    // Previous restarts the album's first track; play/pause.
    button(&harness, "Pause").click();
    harness.run_ok();
    assert_eq!(harness.state().playback().status(), Status::Paused);
    button(&harness, "Play").click();
    harness.run_ok();
    assert_eq!(harness.state().playback().status(), Status::Playing);

    // The playing track opens its album.
    button(&harness, "Now playing: Polar Night by Aurora Fields").click();
    harness.run_ok();
    let app = harness.state();
    let Page::Album(id) = app.page() else {
        panic!("{:?}", app.page());
    };
    let album = app.library_view().unwrap().album(id).unwrap();
    assert_eq!(album.name, "Northern Lights");

    // The queue opens and closes from the player.
    button(&harness, "Show the queue").click();
    harness.run_ok();
    harness.get_by_label("Playing Next");
    button(&harness, "Hide the queue").click();
    harness.run_ok();
    assert!(harness.query_by_label("Playing Next").is_none());
}

/// Plays the album Northern Lights from its page.
fn play_northern_lights(harness: &mut Harness<'_, PlayerApp>) {
    open_page(harness, "Albums");
    button(harness, "Northern Lights").click();
    harness.run_ok();
    button(harness, "Play album").click();
    harness.run_ok();
}

#[test]
fn a_new_file_shows_up_without_pressing_rescan() {
    let (fixture, mut harness, log) = loaded_with(|options| options.scan_timing = quick_scans());
    assert!(harness.state().is_watching(), "on by default");
    assert_eq!(harness.state().watch_problem(), None);
    // Something plays and an album page is open: the scan must leave both alone.
    play_northern_lights(&mut harness);
    assert_eq!(calls(&log), ["start 01.wav"]);
    let page = harness.state().page().clone();
    let before = harness.state().library().unwrap().library.tracks.len();

    fixture::write_track(
        &fixture.music.join("Fresh Artist").join("01.wav"),
        &fixture::TrackSpec {
            title: "Fresh Paint",
            artist: "Fresh Artist",
            album: "First Light",
            album_artist: None,
            number: 1,
            year: 2026,
            genre: "Pop",
            seconds: 1,
            picture: None,
        },
    )
    .unwrap();
    wait_for(&mut harness, "the new track", |app| {
        !app.is_scanning()
            && app.library().is_some_and(|loaded| {
                loaded.library.tracks.len() == before + 1
                    && loaded
                        .library
                        .tracks
                        .iter()
                        .any(|track| track.title == "Fresh Paint")
            })
    });
    let app = harness.state();
    assert_eq!(app.page(), &page, "still on the album page");
    assert_eq!(app.playback().status(), Status::Playing);
    assert_eq!(app.playback().current().unwrap().title, "Polar Night");
    assert_eq!(upcoming(&harness).len(), 4, "the queue is unchanged");
    assert!(calls(&log).is_empty(), "playback was not interrupted");

    // The new track is found like any other.
    search_for(&mut harness, "Fresh Paint");
    button(&harness, "Fresh Paint");
}

#[test]
fn a_removed_album_leads_back_to_the_albums() {
    let (fixture, mut harness, _log) = loaded_with(|options| options.scan_timing = quick_scans());
    open_page(&mut harness, "Albums");
    button(&harness, "Electric Garden").click();
    harness.run_ok();
    assert!(matches!(harness.state().page(), Page::Album(_)));
    std::fs::remove_dir_all(fixture.music.join("Neon Bloom").join("Electric Garden")).unwrap();
    wait_for(&mut harness, "the albums page", |app| {
        app.page() == &Page::Albums
    });
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Electric Garden")
            .is_none()
    );
    button(&harness, "Northern Lights");
}

#[test]
fn the_automatic_scan_can_be_turned_off_and_says_when_it_falls_back() {
    let (fixture, mut harness, _log) = loaded_with(|options| {
        options.scan_timing = ScanTiming {
            simulate_problem: Some(WatchProblem::NetworkShare),
            ..quick_scans()
        };
    });
    assert_eq!(
        harness.state().watch_problem(),
        Some(WatchProblem::NetworkShare)
    );
    open_page(&mut harness, "Settings");
    harness.get_by_label(
        "The folder is on a network share, so changes are looked for every 10 minutes instead.",
    );
    let switch = "Scan automatically when files change";
    harness
        .get_by_role_and_label(Role::CheckBox, switch)
        .click();
    harness.run_ok();
    assert!(!harness.state().settings().auto_scan);
    assert!(!harness.state().is_watching());
    harness.get_by_label("Changes show after Rescan or the next start.");
    let (saved, _) = Settings::load(fixture.paths.settings_file.as_ref().unwrap());
    assert!(!saved.auto_scan, "remembered");

    harness
        .get_by_role_and_label(Role::CheckBox, switch)
        .click();
    harness.run_ok();
    assert!(harness.state().settings().auto_scan);
    assert!(harness.state().is_watching());
    // eframe keeps the window's size and position, not the state of the interface.
    assert!(!eframe::App::persist_egui_memory(harness.state()));
}

#[test]
fn the_queue_panel_removes_moves_and_clears_tracks() {
    let (_fixture, mut harness, log) = loaded();
    play_northern_lights(&mut harness);
    assert_eq!(calls(&log), ["start 01.wav"]);
    button(&harness, "Show the queue").click();
    harness.run_ok();

    // The cross on a row.
    button(&harness, "Remove Snowfield from the queue").click();
    harness.run_ok();
    assert_eq!(
        upcoming(&harness),
        ["Glass Harbour", "Lanterns", "Afterglow"]
    );

    // The menu of a row: Play Next moves it to the top.
    button(&harness, "Queue options for Afterglow").click();
    harness.run_ok();
    button(&harness, "Play Next").click();
    harness.run_ok();
    assert_eq!(
        upcoming(&harness),
        ["Afterglow", "Glass Harbour", "Lanterns"]
    );

    // A right click opens the same menu.
    button(&harness, "Up next: Glass Harbour").click_secondary();
    harness.run_ok();
    button(&harness, "Remove from Queue").click();
    harness.run_ok();
    assert_eq!(upcoming(&harness), ["Afterglow", "Lanterns"]);

    // Dragging a row moves it.
    let from = button(&harness, "Up next: Lanterns").rect().center();
    let to = button(&harness, "Up next: Afterglow").rect().center();
    harness.hover_at(from);
    harness.step();
    harness.drag_at(from);
    harness.step();
    for step in 1..=8 {
        harness.hover_at(from + (to - from) * (step as f32 / 8.0));
        harness.step();
    }
    harness.drop_at(to);
    harness.run_ok();
    assert_eq!(upcoming(&harness), ["Lanterns", "Afterglow"]);

    assert!(calls(&log).is_empty(), "the current track plays on");
    assert_eq!(harness.state().playback().status(), Status::Playing);
    button(&harness, "Now playing: Polar Night by Aurora Fields");

    // Clear removes everything after the current track.
    button(&harness, "Clear").click();
    harness.run_ok();
    assert!(upcoming(&harness).is_empty());
    harness.get_by_label("This is the last track.");
    assert_eq!(
        harness.state().playback().current().unwrap().title,
        "Polar Night"
    );
    assert!(calls(&log).is_empty());
}

#[test]
fn the_queue_can_be_edited_with_shuffle_on() {
    let (_fixture, mut harness, log) = loaded();
    play_northern_lights(&mut harness);
    button(&harness, "Shuffle: off").click();
    harness.run_ok();
    assert!(harness.state().playback().shuffle());
    button(&harness, "Show the queue").click();
    harness.run_ok();
    let mut expected = upcoming(&harness);
    assert_eq!(expected.len(), 4);

    let removed = expected.remove(2);
    button(&harness, &format!("Remove {removed} from the queue")).click();
    harness.run_ok();
    assert_eq!(upcoming(&harness), expected);

    let last = expected.pop().unwrap();
    expected.insert(0, last.clone());
    button(&harness, &format!("Queue options for {last}")).click();
    harness.run_ok();
    button(&harness, "Play Next").click();
    harness.run_ok();
    assert_eq!(upcoming(&harness), expected);

    assert_eq!(calls(&log), ["start 01.wav"], "only the first start");
    assert_eq!(
        harness.state().playback().current().unwrap().title,
        "Polar Night"
    );
    button(&harness, "Next").click();
    harness.run_ok();
    assert_eq!(harness.state().playback().current().unwrap().title, last);
}

#[test]
fn the_queue_and_the_position_are_restored_paused() {
    let fixture = fixture();
    write_settings(&fixture.paths, Some(&fixture.music));
    let (output, log) = FakeOutput::with_log();
    let mut harness = make_harness(&fixture, output);
    wait_for(&mut harness, "the library", |app| {
        app.library().is_some() && !app.is_scanning()
    });
    play_northern_lights(&mut harness);
    button(&harness, "Next").click();
    harness.run_ok();
    button(&harness, "Next").click();
    harness.run_ok();
    button(&harness, "Now playing: Snowfield by Aurora Fields");
    button(&harness, "Show the queue").click();
    harness.run_ok();
    button(&harness, "Remove Lanterns from the queue").click();
    harness.run_ok();
    log.lock().unwrap().position = Duration::from_secs(1);
    button(&harness, "Pause").click();
    harness.run_ok();
    drop(harness);
    assert!(fixture.paths.queue_file.as_ref().unwrap().exists());

    // Afterglow is deleted before the next start.
    std::fs::remove_file(fixture.music.join("Aurora Fields/Northern Lights/05.wav")).unwrap();
    let (output, log) = FakeOutput::with_log();
    let mut harness = make_harness(&fixture, output);
    wait_for(&mut harness, "the restored queue", |app| {
        app.library().is_some() && !app.is_scanning() && app.playback().current().is_some()
    });
    let playback = harness.state().playback();
    assert_eq!(playback.status(), Status::Paused);
    assert_eq!(playback.current().unwrap().title, "Snowfield");
    assert_eq!(playback.position(), Duration::from_secs(1));
    assert_eq!(
        playback.queue().len(),
        3,
        "Polar Night and Glass Harbour stay"
    );
    assert!(
        upcoming(&harness).is_empty(),
        "Lanterns removed, Afterglow gone"
    );
    assert!(calls(&log).is_empty(), "nothing plays by itself");
    button(&harness, "Now playing: Snowfield by Aurora Fields");

    button(&harness, "Play").click();
    harness.run_ok();
    assert_eq!(calls(&log), ["start 03.wav", "seek 1"]);
    assert_eq!(harness.state().playback().status(), Status::Playing);
    button(&harness, "Previous").click();
    harness.run_ok();
    button(&harness, "Now playing: Glass Harbour by Aurora Fields");
}

#[test]
fn when_the_current_track_is_gone_the_rest_of_the_queue_waits() {
    let fixture = fixture();
    write_settings(&fixture.paths, Some(&fixture.music));
    let (output, _log) = FakeOutput::with_log();
    let mut harness = make_harness(&fixture, output);
    wait_for(&mut harness, "the library", |app| {
        app.library().is_some() && !app.is_scanning()
    });
    play_northern_lights(&mut harness);
    button(&harness, "Pause").click();
    harness.run_ok();
    drop(harness);

    std::fs::remove_file(fixture.music.join("Aurora Fields/Northern Lights/01.wav")).unwrap();
    let (output, log) = FakeOutput::with_log();
    let mut harness = make_harness(&fixture, output);
    wait_for(&mut harness, "the restored queue", |app| {
        app.library().is_some() && !app.is_scanning() && !app.playback().queue().is_empty()
    });
    assert_eq!(harness.state().playback().status(), Status::Stopped);
    assert!(harness.state().playback().current().is_none());
    assert_eq!(
        upcoming(&harness),
        ["Glass Harbour", "Snowfield", "Lanterns", "Afterglow"]
    );
    harness.get_by_label("Nothing playing");
    button(&harness, "Show the queue").click();
    harness.run_ok();
    harness.get_by_label("Press play to start the first track.");
    button(&harness, "Up next: Glass Harbour");

    button(&harness, "Play").click();
    harness.run_ok();
    assert_eq!(calls(&log), ["start 02.wav"]);
    button(&harness, "Now playing: Glass Harbour by Aurora Fields");
}

#[test]
fn the_system_media_controls_drive_playback_and_see_what_plays() {
    let (controls, media) = FakeMediaControls::with_log();
    let (_fixture, mut harness, log) = loaded_with(move |options| {
        options.media = Some(Box::new(controls));
    });
    let published = |media: &Arc<Mutex<rustmusic_player::media::FakeMediaLog>>| {
        media
            .lock()
            .unwrap()
            .published
            .last()
            .cloned()
            .flatten()
            .map(|now| (now.title, now.artist, now.album, now.status))
    };
    assert_eq!(published(&media), None, "nothing plays yet");
    play_northern_lights(&mut harness);
    assert_eq!(
        published(&media),
        Some((
            "Polar Night".to_owned(),
            "Aurora Fields".to_owned(),
            "Northern Lights".to_owned(),
            Status::Playing
        ))
    );

    // The play/pause key.
    media.lock().unwrap().pending.push(MediaCommand::Toggle);
    harness.step();
    harness.run_ok();
    assert_eq!(harness.state().playback().status(), Status::Paused);
    assert_eq!(published(&media).unwrap().3, Status::Paused);
    // The next key, then play.
    media.lock().unwrap().pending.push(MediaCommand::Next);
    media.lock().unwrap().pending.push(MediaCommand::Pause);
    harness.step();
    harness.run_ok();
    assert_eq!(
        published(&media).map(|now| now.0),
        Some("Glass Harbour".to_owned())
    );
    media.lock().unwrap().pending.push(MediaCommand::Play);
    media.lock().unwrap().pending.push(MediaCommand::Raise);
    harness.step();
    harness.run_ok();
    assert_eq!(harness.state().playback().status(), Status::Playing);
    assert_eq!(
        calls(&log),
        ["start 01.wav", "pause", "start 02.wav", "pause", "resume"]
    );
}

/// A result of the update check, as the background check sends it.
fn send_update(harness: &mut Harness<'_, PlayerApp>, event: UpdateEvent) {
    harness.state().update_sender().send(event).unwrap();
    harness.step();
    harness.run_ok();
}

fn installed_9_9_9() -> UpdateEvent {
    UpdateEvent::Finished(Outcome::Installed {
        version: Version::new(9, 9, 9),
        restart: RestartPlan {
            program: PathBuf::from("/nowhere/rustmusic"),
            bundle: None,
        },
    })
}

fn is_disabled(harness: &Harness<'_, PlayerApp>, label: &str) -> bool {
    button(harness, label).accesskit_node().is_disabled()
}

#[test]
fn the_updates_section_shows_where_updates_are() {
    let (fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Settings");
    harness.get_by_label("Updates").scroll_to_me();
    harness.run_ok();
    let running = env!("CARGO_PKG_VERSION");
    harness.get_by_label(&format!(
        "RustMusic {running} has not looked for a new version yet."
    ));
    assert!(!is_disabled(&harness, "Check now"));
    assert!(harness.query_by_label("Open the releases page").is_none());
    assert!(
        harness
            .query_by_label("RustMusic 5.9.0 is available.")
            .is_none()
    );
    assert!(harness.query_by_label("Restart now").is_none());

    // On by default; turning it off is remembered.
    let switch = "Update automatically";
    assert!(harness.state().settings().auto_update);
    harness
        .get_by_role_and_label(Role::CheckBox, switch)
        .scroll_to_me();
    harness.run_ok();
    harness
        .get_by_role_and_label(Role::CheckBox, switch)
        .click();
    harness.run_ok();
    assert!(!harness.state().settings().auto_update);
    let (saved, _) = Settings::load(fixture.paths.settings_file.as_ref().unwrap());
    assert!(!saved.auto_update, "remembered");

    // While a check runs, Check now waits.
    send_update(
        &mut harness,
        UpdateEvent::Progress(Progress::Downloading(Version::new(5, 9, 0))),
    );
    harness.get_by_label("Downloading 5.9.0…");
    assert!(is_disabled(&harness, "Check now"));

    send_update(
        &mut harness,
        UpdateEvent::Finished(Outcome::UpToDate {
            current: Version::parse(running).unwrap(),
            latest: Version::parse(running),
        }),
    );
    harness.get_by_label(&format!("RustMusic {running} is up to date."));
    assert!(!is_disabled(&harness, "Check now"));

    // Offline: said in the status line only, without a notice.
    send_update(
        &mut harness,
        UpdateEvent::Finished(Outcome::CouldNotCheck {
            error: "no connection".to_owned(),
        }),
    );
    harness.get_by_label("Could not look for a new version. Is this computer online?");
    assert!(harness.state().notices().is_empty());
    assert!(!harness.state().update_notice_visible());

    // A folder that cannot be written: the releases page is offered, in the section and in
    // the notice.
    send_update(
        &mut harness,
        UpdateEvent::Finished(Outcome::Available {
            version: Version::new(5, 9, 0),
            reason: CannotInstall::NotWritable,
        }),
    );
    harness.get_by_label("5.9.0 is available, but RustMusic cannot write to its folder.");
    assert!(harness.state().update_notice_visible());
    harness.get_by_label("RustMusic 5.9.0 is available.");
    let page_buttons = harness.query_all_by_role_and_label(Role::Button, "Open the releases page");
    assert_eq!(page_buttons.count(), 2, "in the section and in the notice");

    // Installed: Restart now, and no second check before the restart.
    send_update(&mut harness, installed_9_9_9());
    harness.get_by_label("9.9.9 is installed. Restart RustMusic to use it.");
    assert!(is_disabled(&harness, "Check now"));
    let restart_buttons = harness.query_all_by_role_and_label(Role::Button, "Restart now");
    assert_eq!(
        restart_buttons.count(),
        2,
        "in the section and in the notice"
    );
    assert!(harness.query_by_label("Open the releases page").is_none());
    assert!(
        harness
            .query_by_label("RustMusic 5.9.0 is available.")
            .is_none()
    );
}

#[test]
fn the_installed_notice_offers_a_restart_or_later() {
    let (_fixture, mut harness, _log) = loaded();
    send_update(&mut harness, installed_9_9_9());
    assert!(harness.state().update_notice_visible());
    let notice = harness.get_by_label("RustMusic 9.9.9 is installed.").rect();
    // Above the floating player: the playback controls stay free.
    let play = button(&harness, "Play").rect();
    assert!(notice.bottom() < play.top(), "{notice:?} {play:?}");

    button(&harness, "Later").click();
    harness.run_ok();
    assert!(!harness.state().update_notice_visible());
    assert!(
        harness
            .query_by_label("RustMusic 9.9.9 is installed.")
            .is_none()
    );
    assert!(!harness.state().restart_requested());
    // The settings still say it.
    open_page(&mut harness, "Settings");
    harness.get_by_label("9.9.9 is installed. Restart RustMusic to use it.");

    let (_fixture, mut harness, _log) = loaded();
    send_update(&mut harness, installed_9_9_9());
    button(&harness, "Restart now").click();
    harness.run_ok();
    assert!(harness.state().restart_requested());
}

#[test]
fn a_version_that_was_not_installed_is_announced_once() {
    let available = |reason| {
        UpdateEvent::Finished(Outcome::Available {
            version: Version::new(9, 9, 9),
            reason,
        })
    };
    let text = "RustMusic 9.9.9 is available.";
    for (case, event, shown) in [
        ("not writable", available(CannotInstall::NotWritable), true),
        ("translocated", available(CannotInstall::Translocated), true),
        ("other build", available(CannotInstall::OtherBuild), true),
        (
            "not its AppImage",
            available(CannotInstall::NotAppImage),
            true,
        ),
        (
            "failed",
            UpdateEvent::Finished(Outcome::Failed {
                version: Version::new(9, 9, 9),
                error: "bad sum".to_owned(),
            }),
            true,
        ),
        ("busy", available(CannotInstall::Busy), false),
        (
            "no file for this system",
            available(CannotInstall::NoPackage),
            false,
        ),
        (
            "offline",
            UpdateEvent::Finished(Outcome::CouldNotCheck {
                error: "no connection".to_owned(),
            }),
            false,
        ),
    ] {
        let (_fixture, mut harness, _log) = loaded();
        send_update(&mut harness, event);
        assert_eq!(harness.state().update_notice_visible(), shown, "{case}");
        assert_eq!(harness.query_by_label(text).is_some(), shown, "{case}");
        if !shown {
            continue;
        }
        // Above the floating player: the playback controls stay free.
        let notice = harness.get_by_label(text).rect();
        let play = button(&harness, "Play").rect();
        assert!(notice.bottom() < play.top(), "{case}: {notice:?} {play:?}");
        assert!(harness.query_by_label("Restart now").is_none(), "{case}");
        button(&harness, "Open the releases page").click();
        harness.run_ok();
        button(&harness, "Later").click();
        harness.run_ok();
        assert!(!harness.state().update_notice_visible(), "{case}");
        assert!(harness.query_by_label(text).is_none(), "{case}");
    }
}

#[test]
fn a_program_already_replaced_offers_a_restart() {
    let (_fixture, mut harness, _log) = loaded();
    send_update(
        &mut harness,
        UpdateEvent::Finished(Outcome::Replaced {
            restart: RestartPlan {
                program: PathBuf::from("/nowhere/rustmusic"),
                bundle: None,
            },
        }),
    );
    harness.get_by_label("A newer RustMusic is already installed.");
    open_page(&mut harness, "Settings");
    harness.get_by_label("A newer RustMusic is already installed. Restart RustMusic to use it.");
    assert!(is_disabled(&harness, "Check now"));
    let restart_buttons = harness.query_all_by_role_and_label(Role::Button, "Restart now");
    assert_eq!(restart_buttons.count(), 2);
    open_page(&mut harness, "Home");
    button(&harness, "Restart now").click();
    harness.run_ok();
    assert!(harness.state().restart_requested());
}

/// Whether two lengths are the same to within half a pixel.
fn same(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.5
}

#[test]
fn the_sidebar_floats_at_the_left_side_of_the_window() {
    let (_fixture, mut harness, _log) = loaded();
    for size in [egui::vec2(1280.0, 800.0), egui::vec2(900.0, 600.0)] {
        harness.set_size(size);
        harness.run_ok();
        let rect = harness.state().sidebar_rect().unwrap();
        assert!(same(rect.left(), SHELL_GAP), "{size:?}: {rect:?}");
        assert!(same(rect.top(), SHELL_GAP), "{size:?}: {rect:?}");
        assert!(
            same(rect.bottom(), size.y - SHELL_GAP),
            "{size:?}: {rect:?}"
        );
        assert!(same(rect.right(), SIDEBAR_WIDTH), "{size:?}: {rect:?}");
        let page = harness.state().page_area().unwrap();
        assert!(same(page.left(), SIDEBAR_WIDTH), "{size:?}: {page:?}");
        let name = harness.get_by_label("RustMusic").rect();
        assert!(rect.shrink(12.0).contains_rect(name), "{size:?}: {name:?}");
    }
}

#[test]
fn the_queue_floats_at_the_right_side_under_the_window_buttons() {
    let (_fixture, mut harness, _log) = loaded();
    button(&harness, "Show the queue").click();
    harness.run_ok();
    for size in [egui::vec2(1280.0, 800.0), egui::vec2(900.0, 600.0)] {
        harness.set_size(size);
        harness.run_ok();
        let rect = harness.state().queue_rect().unwrap();
        assert!(same(rect.right(), size.x - SHELL_GAP), "{size:?}: {rect:?}");
        assert!(rect.top() >= titlebar::HEIGHT, "{size:?}: {rect:?}");
        assert!(
            same(rect.bottom(), size.y - SHELL_GAP),
            "{size:?}: {rect:?}"
        );
        // The page lies between the two panes, under neither.
        let sidebar = harness.state().sidebar_rect().unwrap();
        let page = harness.state().page_area().unwrap();
        assert!(same(page.left(), sidebar.right()), "{size:?}: {page:?}");
        assert!(same(page.right(), rect.left()), "{size:?}: {page:?}");
        let title = harness.get_by_label("Playing Next").rect();
        assert!(
            rect.shrink(13.5).contains_rect(title),
            "{size:?}: {title:?}"
        );
    }
    button(&harness, "Hide the queue").click();
    harness.run_ok();
    assert!(harness.state().queue_rect().is_none());
}

/// The cursor egui asks for with the pointer at `pos`.
fn cursor_at(harness: &mut Harness<'_, PlayerApp>, pos: egui::Pos2) -> egui::CursorIcon {
    harness.hover_at(pos);
    harness.step();
    harness.run_ok();
    harness.output().platform_output.cursor_icon
}

/// The cursor over the node with this role and label (scrolled into view first).
fn cursor_over(harness: &mut Harness<'_, PlayerApp>, role: Role, label: &str) -> egui::CursorIcon {
    harness.get_by_role_and_label(role, label).scroll_to_me();
    harness.run_ok();
    let centre = harness.get_by_role_and_label(role, label).rect().center();
    cursor_at(harness, centre)
}

const HAND: egui::CursorIcon = egui::CursorIcon::PointingHand;
const ARROW: egui::CursorIcon = egui::CursorIcon::Default;

#[test]
fn the_cursor_is_a_hand_over_what_acts_on_one_click() {
    let (_fixture, mut harness, _log) = loaded();
    // A sidebar row, a section title that opens a page, and the page background.
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Albums"),
        HAND,
        "sidebar row"
    );
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Show all recently added albums"),
        HAND,
        "section title"
    );
    let sidebar = harness.state().sidebar_rect().unwrap();
    let background = egui::pos2(sidebar.right() + 600.0, 80.0);
    assert_eq!(
        cursor_at(&mut harness, background),
        ARROW,
        "page background"
    );

    // An album card; then on the album page a track row's body (one click only selects it),
    // its three dots, and a row of the menu they open.
    open_page(&mut harness, "Albums");
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Northern Lights"),
        HAND,
        "album card"
    );
    button(&harness, "Northern Lights").click();
    harness.run_ok();
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Glass Harbour"),
        ARROW,
        "track row body"
    );
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "More options for Glass Harbour"),
        HAND,
        "three dots"
    );
    button(&harness, "More options for Glass Harbour").click();
    harness.run_ok();
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Play Next"),
        HAND,
        "menu row"
    );
    harness.key_press(egui::Key::Escape);
    harness.run_ok();

    // The floating player while music plays: an icon button, play/pause and the seek bar.
    button(&harness, "Play album").click();
    harness.run_ok();
    wait_for(&mut harness, "playback", |app| {
        app.playback().current().is_some()
    });
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Pause"),
        HAND,
        "play/pause"
    );
    assert_eq!(
        cursor_over(&mut harness, Role::Slider, "Seek"),
        HAND,
        "seek bar"
    );
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Show the queue"),
        HAND,
        "icon button"
    );
    // The queue's remove cross.
    button(&harness, "Show the queue").click();
    harness.run_ok();
    assert_eq!(
        cursor_over(
            &mut harness,
            Role::Button,
            "Remove Snowfield from the queue"
        ),
        HAND,
        "remove cross"
    );
    button(&harness, "Hide the queue").click();
    harness.run_ok();

    // Settings: a text button, a switch, and a disabled button (the arrow).
    open_page(&mut harness, "Settings");
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Change folder…"),
        HAND,
        "text button"
    );
    assert_eq!(
        cursor_over(
            &mut harness,
            Role::CheckBox,
            "Scan automatically when files change"
        ),
        HAND,
        "switch"
    );
    send_update(&mut harness, UpdateEvent::Progress(Progress::Looking));
    assert!(is_disabled(&harness, "Check now"));
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Check now"),
        ARROW,
        "disabled button"
    );

    // The "installed" notice's button.
    send_update(&mut harness, installed_9_9_9());
    open_page(&mut harness, "Home");
    assert_eq!(
        cursor_over(&mut harness, Role::Button, "Restart now"),
        HAND,
        "notice button"
    );

    // The search field keeps the text cursor.
    let field = harness.get_by_role(Role::TextInput).rect().center();
    assert_eq!(
        cursor_at(&mut harness, field),
        egui::CursorIcon::Text,
        "search field"
    );
}

/// A harness on the fixture library with the long album added (its page scrolls).
fn loaded_long() -> (Fixture, Harness<'static, PlayerApp>, Arc<Mutex<FakeLog>>) {
    let fixture = fixture();
    fixture::write_long_album(&fixture.music, false).unwrap();
    write_settings(&fixture.paths, Some(&fixture.music));
    let (output, log) = FakeOutput::with_log();
    let mut harness = make_harness(&fixture, output);
    wait_for(&mut harness, "the library", |app| {
        app.library().is_some() && !app.is_scanning()
    });
    (fixture, harness, log)
}

/// Checks that the page's scroll area spans the page area and that its bar is at the page's
/// edge, at least 8 points clear of the row fills (here the row named `row`).
fn assert_scroll_reaches_the_edge(harness: &Harness<'_, PlayerApp>, row: &str, case: &str) {
    use rustmusic_player::theme::{SCROLL_BAR_EDGE, SCROLL_BAR_WIDTH};
    let area = harness.state().page_area().unwrap();
    let scroll = harness.state().page_scroll_rect().unwrap();
    assert!(
        same(scroll.left(), area.left()),
        "{case}: {scroll:?} {area:?}"
    );
    assert!(
        same(scroll.right(), area.right()),
        "{case}: {scroll:?} {area:?}"
    );
    assert!(
        same(scroll.bottom(), area.bottom()),
        "{case}: {scroll:?} {area:?}"
    );
    // The bar (at its widest) is drawn at the scroll area's right edge, a few points in.
    let bar_right = scroll.right() - SCROLL_BAR_EDGE;
    let bar_left = bar_right - SCROLL_BAR_WIDTH;
    assert!(
        area.right() - bar_right <= 6.0,
        "{case}: {bar_right} {area:?}"
    );
    let fill = button(harness, row).rect();
    assert!(
        bar_left - fill.right() >= 8.0,
        "{case}: bar {bar_left}, row {fill:?}"
    );
}

/// Presses and releases the mouse's back button, on the thin edge left of the sidebar (where
/// nothing is).
fn press_mouse_back(harness: &mut Harness<'_, PlayerApp>) {
    for pressed in [true, false] {
        harness.event(egui::Event::PointerButton {
            pos: egui::pos2(3.0, 300.0),
            button: egui::PointerButton::Extra1,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    harness.run_ok();
}

/// Checks that a detail page has only the bar of the window above its cover or picture: no
/// title and no rescan button, and the picture right under the bar, at the page's margin.
fn assert_nothing_above_the_picture(harness: &Harness<'_, PlayerApp>, case: &str) {
    let label = "Rescan the music folder";
    assert!(harness.query_by_label(label).is_none(), "{case}: {label}");
    let area = harness.state().page_area().unwrap();
    let picture = harness.state().detail_picture().unwrap();
    let left = picture.left() - area.left();
    let top = picture.top() - area.top();
    assert!(same(top, PAGE_TOP), "{case}: top {top}");
    let margin = rustmusic_player::layout::page_margin(area.width());
    assert!(
        (left - margin).abs() <= 1.0,
        "{case}: left {left}, margin {margin}"
    );
}

#[test]
fn a_detail_page_scrolls_from_the_top_with_nothing_above_its_picture() {
    let (_fixture, mut harness, _log) = loaded_long();
    open_page(&mut harness, "Albums");
    button(&harness, fixture::LONG_ALBUM).scroll_to_me();
    harness.run_ok();
    button(&harness, fixture::LONG_ALBUM).click();
    harness.run_ok();
    assert!(matches!(harness.state().page(), Page::Album(_)));
    for (size, queue) in [
        (egui::vec2(1280.0, 800.0), false),
        (egui::vec2(1920.0, 1080.0), false),
        (egui::vec2(900.0, 600.0), false),
        (egui::vec2(1280.0, 800.0), true),
    ] {
        harness.set_size(size);
        harness.state_mut().set_queue_visible(queue);
        harness.run_ok();
        let case = format!("{size:?}, queue {queue}");
        let area = harness.state().page_area().unwrap();
        let scroll = harness.state().page_scroll_rect().unwrap();
        // From the very top of the page area.
        assert!(
            same(scroll.top(), area.top()),
            "{case}: {scroll:?} {area:?}"
        );
        assert_scroll_reaches_the_edge(&harness, "Clocking In", &case);
        assert_nothing_above_the_picture(&harness, &format!("album, {case}"));
    }
    harness.state_mut().set_queue_visible(false);
    harness.set_size(egui::vec2(1280.0, 800.0));
    harness.run_ok();

    // Scrolling moves the content, cover included.
    let cover = harness.state().detail_picture().unwrap();
    let first = button(&harness, "Clocking In").rect();
    button(&harness, "Morning, Finally").scroll_to_me();
    harness.run_ok();
    let first_after = button(&harness, "Clocking In").rect();
    assert!(
        first_after.top() < first.top() - 50.0,
        "{first:?} {first_after:?}"
    );
    if let Some(cover_after) = harness.state().detail_picture() {
        assert!(cover_after.top() < cover.top(), "{cover:?} {cover_after:?}");
    }
    harness.key_press(Key::Escape);
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Albums);

    // An artist page: the same, at a wide and a narrow size.
    open_page(&mut harness, "Artists");
    button(&harness, "Aurora Fields").click();
    harness.run_ok();
    assert!(matches!(harness.state().page(), Page::Artist(_)));
    for size in [egui::vec2(1280.0, 800.0), egui::vec2(900.0, 600.0)] {
        harness.set_size(size);
        harness.run_ok();
        assert_nothing_above_the_picture(&harness, &format!("artist, {size:?}"));
    }
    harness.set_size(egui::vec2(1280.0, 800.0));
    harness.run_ok();
    harness.key_press(Key::Escape);
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Artists);
}

#[test]
fn the_mouse_back_button_goes_back_but_not_while_a_menu_is_open() {
    let (_fixture, mut harness, _log) = loaded();
    // Nothing to go back to: nothing happens.
    press_mouse_back(&mut harness);
    assert_eq!(harness.state().page(), &Page::Home);
    open_page(&mut harness, "Albums");
    button(&harness, "Northern Lights").click();
    harness.run_ok();
    assert!(matches!(harness.state().page(), Page::Album(_)));
    // An open menu keeps the page.
    button(&harness, "More options for Glass Harbour").click();
    harness.run_ok();
    button(&harness, "Play Next");
    press_mouse_back(&mut harness);
    assert!(matches!(harness.state().page(), Page::Album(_)));
    // Once the menu is closed, the button goes back.
    if harness
        .query_by_role_and_label(Role::Button, "Play Next")
        .is_some()
    {
        harness.key_press(Key::Escape);
        harness.run_ok();
    }
    assert!(matches!(harness.state().page(), Page::Album(_)));
    press_mouse_back(&mut harness);
    assert_eq!(harness.state().page(), &Page::Albums);
    // It also works while the search field has the focus.
    harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.run_ok();
    harness.step();
    assert_eq!(harness.state().page(), &Page::Search);
    assert!(harness.get_by_role(Role::TextInput).is_focused());
    press_mouse_back(&mut harness);
    assert_eq!(harness.state().page(), &Page::Albums);
}

#[test]
fn the_scroll_bars_of_the_lists_sit_at_the_page_edge() {
    let (_fixture, mut harness, _log) = loaded_long();
    open_page(&mut harness, "Tracks");
    for size in [egui::vec2(1280.0, 800.0), egui::vec2(900.0, 600.0)] {
        harness.set_size(size);
        harness.run_ok();
        assert_scroll_reaches_the_edge(&harness, "Sandstorm", &format!("tracks {size:?}"));
    }
}

#[test]
fn the_discord_section_shows_the_switch_and_where_the_connection_is() {
    use rustmusic_player::discord::PresenceStatus;
    let (fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Settings");
    let switch = "Show what I'm listening to on Discord";
    harness
        .get_by_role_and_label(Role::CheckBox, switch)
        .scroll_to_me();
    harness.run_ok();
    harness.get_by_label("Discord");
    harness.get_by_label_contains("your Discord profile shows the track");
    // The tests never connect: Discord counts as not running.
    harness.get_by_label("Discord is not running on this computer.");
    harness
        .state_mut()
        .show_discord_status(Some(PresenceStatus::Connected));
    harness.run_ok();
    harness.get_by_label("Connected to Discord.");
    harness.state_mut().show_discord_status(None);
    harness.run_ok();

    // On by default; switching it off is remembered and says so.
    assert!(harness.state().settings().discord_presence);
    assert_eq!(cursor_over(&mut harness, Role::CheckBox, switch), HAND);
    harness
        .get_by_role_and_label(Role::CheckBox, switch)
        .click();
    harness.run_ok();
    assert!(!harness.state().settings().discord_presence);
    harness.get_by_label("Off.");
    let (saved, _) = Settings::load(fixture.paths.settings_file.as_ref().unwrap());
    assert!(!saved.discord_presence, "remembered");
}

/// The pages of the tabs, in order.
fn tab_pages(harness: &Harness<'_, PlayerApp>) -> Vec<Page> {
    let app = harness.state();
    app.tabs().pages(app.page()).cloned().collect()
}

#[test]
fn tabs_keep_their_own_pages_and_answer_to_the_keyboard() {
    let (_fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Albums");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::T);
    harness.run_ok();
    assert_eq!(tab_pages(&harness), [Page::Albums, Page::Home]);
    assert_eq!(harness.state().page(), &Page::Home);
    open_page(&mut harness, "Tracks");

    // Around with Ctrl+Tab, each with its own page.
    harness.key_press_modifiers(Modifiers::CTRL, Key::Tab);
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Albums);
    harness.key_press_modifiers(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab);
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Tracks);

    // The back button is the tab's own.
    button(&harness, "More options for Voice Memo");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::W);
    harness.run_ok();
    assert_eq!(tab_pages(&harness), [Page::Albums]);
    // The last one stays.
    harness.key_press_modifiers(Modifiers::COMMAND, Key::W);
    harness.run_ok();
    assert_eq!(tab_pages(&harness), [Page::Albums]);
    button(&harness, "New tab").click();
    harness.run_ok();
    assert_eq!(tab_pages(&harness), [Page::Albums, Page::Home]);
}

#[test]
fn a_middle_click_or_ctrl_click_opens_an_album_in_a_tab_behind() {
    let (_fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Albums");
    let card = button(&harness, "Northern Lights").rect().center();
    harness.hover_at(card);
    harness.run_ok();
    for pressed in [true, false] {
        harness.event(egui::Event::PointerButton {
            pos: card,
            button: egui::PointerButton::Middle,
            pressed,
            modifiers: Modifiers::NONE,
        });
        harness.run_ok();
    }
    assert_eq!(harness.state().page(), &Page::Albums, "stays on this page");
    assert_eq!(harness.state().tabs().count(), 2);
    button(&harness, "Desert Bloom").click_modifiers(Modifiers::COMMAND);
    harness.run_ok();
    assert_eq!(harness.state().page(), &Page::Albums);
    assert_eq!(harness.state().tabs().count(), 3);
    let pages = tab_pages(&harness);
    assert!(matches!(pages.get(1), Some(Page::Album(_))), "{pages:?}");
    assert!(matches!(pages.get(2), Some(Page::Album(_))), "{pages:?}");
}

#[test]
fn what_was_heard_shows_on_the_home_page_until_it_is_cleared() {
    let (fixture, mut harness, _log) = loaded();
    assert!(harness.query_by_label("Recently Played").is_none());
    play_northern_lights(&mut harness);
    // The tracks last a second or two: half of one is enough to count.
    let file = fixture.paths.settings_file.as_ref().unwrap();
    let file = file.with_file_name(rustmusic_player::history::FILE);
    wait_for(&mut harness, "the play to count", |_| file.exists());
    open_page(&mut harness, "Home");
    harness.get_by_label("Recently Played");
    // The tracks are the ones played most, not the newest.
    button(&harness, "More options for Polar Night");
    let newest = "More options for Neon Rain";
    assert!(harness.query_by_label(newest).is_none());

    // Played from the shelf, only the tracks played are queued.
    button(&harness, "Polar Night").scroll_to_me();
    harness.run_ok();
    button(&harness, "Polar Night").click();
    harness.run_ok();
    harness.key_press(Key::Enter);
    harness.run_ok();
    let playing = harness.state().playback().current().unwrap();
    assert_eq!(playing.title, "Polar Night");
    assert!(upcoming(&harness).is_empty());

    harness.key_press(Key::Space);
    harness.run_ok();
    open_page(&mut harness, "Settings");
    button(&harness, "Clear play history").scroll_to_me();
    harness.run_ok();
    button(&harness, "Clear play history").click();
    harness.run_ok();
    assert!(is_disabled(&harness, "Clear play history"));
    open_page(&mut harness, "Home");
    assert!(harness.query_by_label("Recently Played").is_none());
}

// On macOS the window keeps the system's own buttons, which no dialog covers.
#[cfg(not(target_os = "macos"))]
#[test]
fn the_window_can_be_closed_while_a_dialog_is_open() {
    let (_fixture, mut harness, _log) = loaded();
    let commands = |harness: &Harness<'_, PlayerApp>| {
        let output = harness
            .output()
            .viewport_output
            .get(&egui::ViewportId::ROOT);
        output.map(|output| format!("{:?}", output.commands))
    };
    harness.state_mut().choose_folder();
    harness.run_ok();
    assert!(harness.state().is_picker_open());
    // One set of buttons, and it works.
    let minimise = button(&harness, "Minimise").rect().center();
    harness.hover_at(minimise);
    harness.run_ok();
    for pressed in [true, false] {
        harness.event(egui::Event::PointerButton {
            pos: minimise,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        harness.step();
    }
    let sent = commands(&harness).unwrap_or_default();
    assert!(sent.contains("Minimized(true)"), "{sent}");
    assert!(harness.state().is_picker_open(), "the dialog stays");
}

#[test]
fn transparency_can_be_turned_off_and_the_choice_is_kept() {
    let (fixture, mut harness, _log) = loaded();
    open_page(&mut harness, "Settings");
    let label = "Reduce transparency";
    let switch = |harness: &Harness<'_, PlayerApp>| {
        harness
            .get_by_role_and_label(Role::CheckBox, label)
            .scroll_to_me();
    };
    switch(&harness);
    harness.run_ok();
    harness.get_by_role_and_label(Role::CheckBox, label).click();
    harness.run_ok();
    assert!(harness.state().settings().reduce_transparency);
    let (saved, _) = Settings::load(fixture.paths.settings_file.as_ref().unwrap());
    assert!(saved.reduce_transparency);
}

#[test]
fn the_arrow_keys_move_the_volume_and_the_position() {
    let (_fixture, mut harness, log) = loaded();
    play_northern_lights(&mut harness);
    harness
        .get_by_role_and_label(Role::Slider, "Volume")
        .focus();
    harness.run_ok();
    let before = harness.state().playback().volume();
    harness.key_press(Key::ArrowLeft);
    harness.run_ok();
    let after = harness.state().playback().volume();
    assert!((before - after - 0.05).abs() < 0.001, "{before} {after}");
    calls(&log);
    harness.get_by_role_and_label(Role::Slider, "Seek").focus();
    harness.run_ok();
    harness.key_press(Key::ArrowRight);
    harness.run_ok();
    let done = calls(&log);
    assert!(done.iter().any(|call| call.starts_with("seek")), "{done:?}");
}
