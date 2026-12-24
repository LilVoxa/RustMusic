//! Opens the real window on a generated library and walks through fixed scenes, so that a script
//! outside can read the program's memory, processor time and graphics use in each of them.
//!
//! `measure <work folder> <tracks> <seconds per scene> <scene> [<scene> ...]`
//!
//! The library is written once in the work folder and used again. Settings, caches and
//! Flacora's data go to the same folder: the listener's own files are never touched, nothing is
//! looked up online, no update is looked for and Discord is not told anything. Each scene starts
//! with a line `scene <name>` on standard output and ends with `frames <name> <count>`.
//!
//! The scenes: `welcome` (no library), `home`, `albums`, `scrolling`, `album`, `album-playing`,
//! `artists`, `artist`, `tracks`, `menu`, `search`, `flacora`, `catalog`, `settings`, `tabs`,
//! `playing`, `queue`, `solid` (no glass from then on), `picker` (stays open) and `minimised`.
//! With 0 tracks the small library of the tests is used. The pictures of the README are `home`,
//! `album-playing`, `search`, `menu` and `catalog`.
//!
//! `MEASURE_SHOTS=<folder>` keeps a picture of every scene, `MEASURE_FULLSCREEN=1` fills the
//! screen, `MEASURE_SIZE=<width>x<height>` sets the size of the window, `MEASURE_LIGHT=1` uses
//! the light theme, `MEASURE_ZOOM=1.5` draws everything larger and `MEASURE_HEARD=1` starts with
//! some tracks played before.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use rustmusic_player::app::{AppOptions, ListId, Page, PlayerApp};
use rustmusic_player::settings::AppPaths;
use rustmusic_player::watcher::ScanTiming;
use rustmusic_player::{audio, fixture, glass, history, native_options, window_frame};

#[path = "../tests/common/mod.rs"]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod common;

/// Tracks of each generated album.
const TRACKS_PER_ALBUM: usize = 12;

/// Counts what the program itself holds on the heap, apart from the graphics driver.
struct Counting;

static HELD: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system's allocator unchanged; only a number is kept beside it.
unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        HELD.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { std::alloc::System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: std::alloc::Layout) {
        HELD.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { std::alloc::System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn say(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

/// Writes `tracks` short files in albums of twelve with a cover each, unless they are there.
fn write_library(folder: &Path, tracks: usize) -> Result<(), String> {
    let done = folder.join(format!("complete-{tracks}.txt"));
    if done.exists() {
        return Ok(());
    }
    // Written by a few threads: thousands of covers take a while in a build without optimisation.
    let next = AtomicUsize::new(0);
    let write = || -> Result<(), String> {
        loop {
            let album = next.fetch_add(1, Ordering::Relaxed);
            if album >= tracks.div_ceil(TRACKS_PER_ALBUM) {
                return Ok(());
            }
            write_album(folder, album, tracks)?;
        }
    };
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..6).map(|_| scope.spawn(write)).collect();
        threads.into_iter().try_for_each(|thread| {
            thread
                .join()
                .unwrap_or_else(|_| Err("a thread stopped".to_owned()))
        })
    })?;
    std::fs::write(done, b"").map_err(|error| error.to_string())
}

/// Writes play counts for a few tracks of the library in `music`.
fn write_history(music: &Path, home: &Path) -> Result<(), String> {
    let root = dunce::canonicalize(music).map_err(|error| error.to_string())?;
    let mut files = Vec::new();
    let mut folders = vec![root];
    while let Some(folder) = folders.pop() {
        let entries = std::fs::read_dir(folder).map_err(|error| error.to_string())?;
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                folders.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut plays = history::PlayHistory::load(Some(home.join(history::FILE)));
    for (index, file) in files.iter().enumerate().step_by(3) {
        for _ in 0..1 + index * 7 % 5 {
            plays.record(
                &file.to_string_lossy(),
                1_790_000_000 + (index * 13 % 29) as u64,
            );
        }
    }
    plays.save();
    Ok(())
}

fn write_album(folder: &Path, album: usize, tracks: usize) -> Result<(), String> {
    let error = |error: std::io::Error| error.to_string();
    let artist = format!("Artist {:03}", album / 4);
    let name = format!("Album {album:04}");
    let place = folder.join(&artist).join(&name);
    std::fs::create_dir_all(&place).map_err(error)?;
    let hue = (album * 47 % 360) as f32;
    let cover = fixture::cover_bytes(hue, album, 640, image::ImageFormat::Jpeg)?;
    std::fs::write(place.join("cover.jpg"), cover).map_err(error)?;
    for number in 0..TRACKS_PER_ALBUM.min(tracks - album * TRACKS_PER_ALBUM) {
        fixture::write_track(
            &place.join(format!("{:02}.wav", number + 1)),
            &fixture::TrackSpec {
                title: &format!("Song {:02} of {album:04}", number + 1),
                artist: &artist,
                album: &name,
                album_artist: Some(&artist),
                number: number as u32 + 1,
                year: 1990 + (album % 36) as u32,
                genre: "Generated",
                // Long enough to play through a scene; the others stay tiny.
                seconds: if number == 0 { 600 } else { 2 },
                picture: None,
            },
        )?;
    }
    Ok(())
}

/// What the timer thread tells the window.
struct Clock {
    scene: AtomicUsize,
    closing: AtomicBool,
}

struct Measure {
    app: PlayerApp,
    scenes: Vec<String>,
    clock: Arc<Clock>,
    /// The scene drawn now; `None` until the library is loaded.
    current: Option<usize>,
    seconds: u64,
    frames: u64,
    started: Instant,
    scene_started: Instant,
    /// Where the pictures go, and whether the scene has its picture.
    shots: Option<PathBuf>,
    shot: bool,
    /// The size of the window in pixels.
    pixels: [u32; 2],
}

impl Measure {
    fn scene(&self) -> &str {
        self.current
            .and_then(|index| self.scenes.get(index))
            .map_or("", String::as_str)
    }

    /// The frames of the scene that ends, and how long the graphics card took for its page and
    /// for its glass (the middle and the slowest of a hundred).
    fn report(&self) {
        say(&format!("frames {} {}", self.scene(), self.frames));
        let held = HELD.load(Ordering::Relaxed) as f64 / 1_048_576.0;
        say(&format!("gpu heap {} {held:.1} MB", self.scene()));
        let times = glass::timing::take();
        let at = |part: fn(&(f32, f32)) -> f32, place: f32| {
            let mut sorted: Vec<f32> = times.iter().map(part).collect();
            sorted.sort_by(f32::total_cmp);
            let index = (sorted.len().saturating_sub(1) as f32 * place) as usize;
            sorted.get(index).copied().unwrap_or_default()
        };
        say(&format!(
            "gpu {} at {}x{} measured {} page {:.3} {:.3} glass {:.3} {:.3}",
            self.scene(),
            self.pixels[0],
            self.pixels[1],
            times.len(),
            at(|time| time.0, 0.5),
            at(|time| time.0, 0.99),
            at(|time| time.1, 0.5),
            at(|time| time.1, 0.99),
        ));
    }

    /// Puts the window in the state of the scene.
    fn enter(&mut self, ctx: &egui::Context, index: usize) {
        if self.current.is_some() {
            self.report();
        }
        self.current = Some(index);
        self.frames = 0;
        self.scene_started = Instant::now();
        self.shot = false;
        let scene = self.scene().to_owned();
        self.app.set_queue_visible(scene == "queue");
        let minimised = scene == "minimised";
        if minimised != ctx.input(|input| input.viewport().minimized.unwrap_or(false)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(minimised));
        }
        if index == 0 && std::env::var_os("MEASURE_FULLSCREEN").is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
        }
        self.pixels = [0, 0];
        let albums = self.app.library().map(|library| &library.library.albums);
        let album = albums
            .and_then(|albums| albums.get(1))
            .map(|album| album.id.clone());
        let artists = self.app.library().map(|library| &library.library.artists);
        let artist = artists
            .and_then(|all| all.first())
            .map(|artist| artist.id.clone());
        match scene.as_str() {
            "album" => self.app.open(Page::Album(album.unwrap_or_default())),
            "artist" => self.app.open(Page::Artist(artist.unwrap_or_default())),
            "artists" => self.app.open_root(Page::Artists),
            "settings" => self.app.open_root(Page::Settings),
            "search" => {
                self.app.open_root(Page::Home);
                self.app.open_search();
                self.app.set_search_text("night");
            }
            "tabs" => {
                self.app.open_root(Page::Home);
                self.app
                    .open_tab(Page::Album(album.unwrap_or_default()), false);
                self.app.open_tab(Page::Artists, true);
            }
            "menu" => self.app.open_root(Page::Tracks),
            "album-playing" => {
                let named = |name: &str| {
                    let albums = &self.app.library()?.library.albums;
                    albums.iter().find(|album| album.name == name)
                };
                let golden = named("Golden Hour").map(|album| album.id.clone());
                let golden = golden.or(album).unwrap_or_default();
                self.app.open(Page::Album(golden.clone()));
                self.app.play_from(&ListId::Album(golden), 0);
                self.app.set_queue_visible(true);
            }
            "catalog" => {
                let downloads = std::env::temp_dir().join("rustmusic-measure-downloads");
                common::fill_flacora(&mut self.app.flacora_mut().app, &downloads);
                self.app.open_root(Page::Flacora);
            }
            "picker" => self.app.choose_folder(),
            "solid" => self.app.set_reduce_transparency(true),
            "flacora" => self.app.open_root(Page::Flacora),
            "home" => self.app.open_root(Page::Home),
            "tracks" => self.app.open_root(Page::Tracks),
            _ => self.app.open_root(Page::Albums),
        }
        let plays = matches!(scene.as_str(), "playing" | "queue" | "minimised");
        if plays && !self.app.playback().is_playing() {
            self.app.play_from(&ListId::AllTracks, 0);
        }
        say(&format!("scene {scene}"));
        ctx.request_repaint();
    }

    fn step(&mut self, ctx: &egui::Context) {
        if self.clock.closing.load(Ordering::Relaxed) {
            self.report();
            self.clock.closing.store(false, Ordering::Relaxed);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.current.is_none() {
            // The first scene waits for the library and its first covers.
            let empty = self.scenes.first().is_some_and(|scene| scene == "welcome");
            let ready = empty || (self.app.library().is_some() && !self.app.is_scanning());
            if !ready || self.started.elapsed() < Duration::from_secs(1) {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            let clock = Arc::clone(&self.clock);
            let (ctx, seconds, count) = (ctx.clone(), self.seconds, self.scenes.len());
            std::thread::spawn(move || {
                for next in 1..=count {
                    // The picture of the scene is taken near its end.
                    std::thread::sleep(Duration::from_millis(seconds * 850));
                    ctx.request_repaint();
                    std::thread::sleep(Duration::from_millis(seconds * 150));
                    if next == count {
                        clock.closing.store(true, Ordering::Relaxed);
                    } else {
                        clock.scene.store(next, Ordering::Relaxed);
                    }
                    ctx.request_repaint();
                }
            });
            self.enter(&self.app_ctx(), 0);
            return;
        }
        let wanted = self.clock.scene.load(Ordering::Relaxed);
        if self.current != Some(wanted) {
            self.enter(ctx, wanted);
        }
    }

    fn take_picture(&mut self, ctx: &egui::Context) {
        let due = self.scene_started.elapsed() >= Duration::from_millis(self.seconds * 780);
        let Some(folder) = self.shots.as_ref().filter(|_| due) else {
            return;
        };
        // The picture arrives during one of the next frames.
        ctx.request_repaint();
        if std::mem::replace(&mut self.shot, true) {
            return;
        }
        let path = folder.join(format!("{}.png", self.scene()));
        ctx.request_screenshot(move |picture| {
            let [width, height] = picture.resolution();
            let bytes: Vec<u8> = picture
                .pixels()
                .iter()
                .flat_map(|pixel| pixel.to_array())
                .collect();
            let (width, height) = (width as u32, height as u32);
            let format = image::ExtendedColorType::Rgba8;
            if let Err(error) = image::save_buffer(&path, &bytes, width, height, format) {
                eprintln!("measure: {}: {error}", path.display());
            }
        });
    }

    fn app_ctx(&self) -> egui::Context {
        self.app.context().clone()
    }
}

impl eframe::App for Measure {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.app.logic(ctx, frame);
        self.step(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.frames += 1;
        self.app.ui(ui, frame);
        let size = ui.ctx().viewport_rect().size() * ui.ctx().pixels_per_point();
        self.pixels = [size.x.round() as u32, size.y.round() as u32];
        self.take_picture(ui.ctx());
        if self.scene() == "scrolling" || self.frames < 20 {
            ui.ctx().request_repaint();
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, input);
        if self.shots.is_some() {
            // The mouse of whoever sits at the computer stays out of the pictures.
            let mouse = |event: &egui::Event| {
                matches!(
                    event,
                    egui::Event::PointerMoved(_) | egui::Event::PointerGone
                )
            };
            input.events.retain(|event| !mouse(event));
        }
        // The scenes that need a click: a right click on a row, and the tab of the catalog.
        let click = match self.scene() {
            "menu" => Some((egui::pos2(620.0, 320.0), egui::PointerButton::Secondary)),
            "catalog" => Some((egui::pos2(417.0, 138.0), egui::PointerButton::Primary)),
            _ => None,
        };
        if let Some((pos, button)) = click.filter(|_| (10..12).contains(&self.frames)) {
            input.events.push(egui::Event::PointerMoved(pos));
            input.events.push(egui::Event::PointerButton {
                pos,
                button,
                pressed: self.frames == 10,
                modifiers: egui::Modifiers::NONE,
            });
        }
        if self.scene() == "scrolling" {
            let centre = input
                .screen_rect
                .map_or(egui::pos2(700.0, 400.0), |rect| rect.center());
            input.events.push(egui::Event::PointerMoved(centre));
            // Down for a while, then up, over and over.
            let down = self.started.elapsed().as_secs() % 4 < 2;
            input.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, if down { -14.0 } else { 14.0 }),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            });
        }
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        self.app.clear_color(visuals)
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn on_exit(&mut self) {
        self.app.shutdown();
    }
}

fn run() -> Result<(), String> {
    let mut arguments = std::env::args().skip(1);
    let work = arguments.next().ok_or("no work folder")?;
    let work = PathBuf::from(work);
    let number = |text: Option<String>| text.and_then(|text| text.parse::<usize>().ok());
    let tracks = number(arguments.next()).ok_or("no number of tracks")?;
    let seconds = number(arguments.next()).ok_or("no seconds")? as u64;
    let scenes: Vec<String> = arguments.collect();
    if scenes.is_empty() {
        return Err("no scene".to_owned());
    }
    let music = work.join(format!("music-{tracks}"));
    let library = scenes.first().is_none_or(|scene| scene != "welcome");
    if library {
        if tracks > 0 {
            write_library(&music, tracks)?;
        } else if !music.exists() {
            fixture::write_library(&music, true).map_err(|error| error.to_string())?;
        }
    }
    let home = work.join(if library { "home" } else { "home-empty" });
    let paths = AppPaths::in_folder(&home);
    let mut options = native_options(&paths);
    options.persist_window = false;
    options.viewport = options.viewport.with_title("RustMusic measure");
    if let Some((width, height)) = std::env::var("MEASURE_SIZE").ok().and_then(|size| {
        let (width, height) = size.split_once('x')?;
        Some((width.parse::<f32>().ok()?, height.parse::<f32>().ok()?))
    }) {
        options.viewport = options.viewport.with_inner_size([width, height]);
    }
    let shots = std::env::var_os("MEASURE_SHOTS").map(PathBuf::from);
    if let Some(folder) = &shots {
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    // The same settings every time, in this folder only.
    let theme = match std::env::var_os("MEASURE_LIGHT") {
        Some(_) => r#"{"theme":"light"}"#,
        None => r#"{"theme":"dark"}"#,
    };
    std::fs::create_dir_all(&home).map_err(|error| error.to_string())?;
    std::fs::write(home.join("settings.json"), theme).map_err(|error| error.to_string())?;
    if std::env::var_os("MEASURE_HEARD").is_some() {
        write_history(&music, &home)?;
    }
    eframe::run_native(
        "RustMusic measure",
        options,
        Box::new(move |cc| {
            glass::install(cc);
            window_frame::install(cc);
            let zoom = std::env::var("MEASURE_ZOOM").ok();
            if let Some(zoom) = zoom.and_then(|zoom| zoom.parse().ok()) {
                cc.egui_ctx.set_zoom_factor(zoom);
            }
            let ctx = cc.egui_ctx.clone();
            let output = audio::RodioOutput::open(Arc::new(move || ctx.request_repaint()));
            let mut app = PlayerApp::new(
                &cc.egui_ctx,
                AppOptions {
                    paths: paths.clone(),
                    output: Box::new(output),
                    music_folder: library.then_some(music),
                    picker_start: None,
                    online_allowed: false,
                    shuffle_seed: Some(1),
                    media: None,
                    scan_timing: ScanTiming::default(),
                    updates_allowed: false,
                    discord_allowed: false,
                    flacora_home: Some(home.join("flacora")),
                    bundled_extensions: &[],
                },
            );
            if rustmusic_player::driver_needs_settling(cc) && std::env::var_os("NOSETTLE").is_none()
            {
                app.settle_driver();
            }
            Ok(Box::new(Measure {
                app,
                scenes,
                clock: Arc::new(Clock {
                    scene: AtomicUsize::new(0),
                    closing: AtomicBool::new(false),
                }),
                current: None,
                seconds,
                frames: 0,
                started: Instant::now(),
                scene_started: Instant::now(),
                shots,
                shot: false,
                pixels: [0, 0],
            }))
        }),
    )
    .map_err(|error| error.to_string())
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("measure: {error}");
            ExitCode::FAILURE
        }
    }
}
