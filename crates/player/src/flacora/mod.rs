//! Flacora inside RustMusic.
//!
//! Flacora owns its extension engine, queue and persistence. This module adapts Rune's event
//! loop to egui and draws the whole application as one RustMusic page, with in-page sections,
//! in RustMusic's own look: rows with hairlines and a "more" menu, pill buttons, rounded
//! fields and grouped settings.
//!
//! A section is drawn from the engine's state as it is (nothing is copied for a frame); what a
//! click asks for is kept as an `Action` and done once the page is drawn.
//!
//! Here: the state the player keeps for Flacora, what goes on between two frames, the native
//! dialogs and the covers. `sections` draws the page, `rows` the rows of its lists and `parts`
//! the small things both use.

mod parts;
mod rows;
mod sections;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::load::SizedTexture;
use eframe::egui::{self, ColorImage, ScrollArea, TextureHandle, TextureOptions, Ui};
use flacora::app::{App, Page};
use flacora::catalog::Kind as CatalogKind;
use flacora::extensions::ExtOption;
use flacora::store::{self, Installed};

use crate::app::PlayerApp;
use crate::covers::Cover;
use crate::flacora_setup::{self, BundledExtensions, Setup};
use crate::widgets;

/// Covers are shown small: their textures are no larger than this, in pixels.
const TEXTURE_SIDE: u32 = 128;
/// How many cover textures are kept.
const TEXTURE_LIMIT: usize = 192;
/// How long the cover textures outlive the page being hidden.
const TEXTURES_KEPT_HIDDEN: Duration = Duration::from_secs(30);
/// How often the window redraws while a notice of Flacora shows: its engine times them on a
/// clock that only runs while frames are drawn.
const NOTICE_TICK: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub enum Section {
    #[default]
    Downloads,
    Catalog,
    Library,
    Extensions,
    Settings,
}

impl Section {
    const ALL: [Self; 5] = [
        Self::Downloads,
        Self::Catalog,
        Self::Library,
        Self::Extensions,
        Self::Settings,
    ];

    /// The section's name, as its tab shows it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Downloads => "Downloads",
            Self::Catalog => "Catalog",
            Self::Library => "Library",
            Self::Extensions => "Extensions",
            Self::Settings => "Settings",
        }
    }

    /// The section that shows a page of the engine.
    fn of(page: Page) -> Self {
        match page {
            Page::Downloads => Self::Downloads,
            Page::Catalog => Self::Catalog,
            Page::Library => Self::Library,
            Page::Extensions => Self::Extensions,
            Page::Settings => Self::Settings,
        }
    }

    fn page(self) -> Page {
        match self {
            Self::Downloads => Page::Downloads,
            Self::Catalog => Page::Catalog,
            Self::Library => Page::Library,
            Self::Extensions => Page::Extensions,
            Self::Settings => Page::Settings,
        }
    }
}

#[derive(Clone, Copy)]
enum DialogKind {
    Output,
    Packages,
    Export,
}

/// A native dialog, open on a thread of its own so that the player goes on.
struct Picker {
    kind: DialogKind,
    task: JoinHandle<Vec<PathBuf>>,
}

/// What a click asks for, done once the page is drawn: the page reads the engine's state
/// while it draws.
type Action = Box<dyn FnOnce(&mut FlacoraState)>;

/// The actions of one frame, in the order of the clicks.
#[derive(Default)]
struct Actions(Vec<Action>);

impl Actions {
    fn push(&mut self, action: impl FnOnce(&mut FlacoraState) + 'static) {
        self.0.push(Box::new(action));
    }

    /// An action on the engine alone.
    fn app(&mut self, action: impl FnOnce(&mut App) + 'static) {
        self.push(move |state| action(&mut state.app));
    }
}

/// A cover to show.
#[derive(Clone, Copy)]
enum CoverRef<'a> {
    /// One Flacora keeps in its cache, by its file: a job's, a history entry's.
    Cached(&'a str),
    /// A catalog's artwork, by its address.
    Catalog(&'a str),
}

impl CoverRef<'_> {
    fn key(&self) -> &str {
        match self {
            Self::Cached(key) | Self::Catalog(key) => key,
        }
    }
}

/// A cover drawn before Flacora had loaded it: asked for once the page is drawn.
enum Wanted {
    Cached(String),
    Catalog(String),
}

/// The covers of the queue, the history and the catalogs as egui textures. Flacora loads and
/// decodes them; a texture is made from its pixels, scaled down, the first time it is drawn.
#[derive(Default)]
struct Covers {
    /// Each texture with the frame it was last drawn in.
    textures: HashMap<String, (TextureHandle, u64)>,
    wanted: Vec<Wanted>,
    /// Flacora's covers made into textures this frame: its decoded copy is then let go.
    made: Vec<String>,
}

impl Covers {
    fn get(&mut self, ctx: &egui::Context, app: &App, cover: Option<CoverRef<'_>>) -> Cover {
        let Some(cover) = cover else {
            return Cover::Missing;
        };
        let key = cover.key();
        let frame = ctx.cumulative_frame_nr();
        if let Some((texture, drawn)) = self.textures.get_mut(key) {
            *drawn = frame;
            return Cover::Ready(SizedTexture::from_handle(texture));
        }
        let image = match cover {
            CoverRef::Cached(path) => app.images.get(path),
            CoverRef::Catalog(url) => app.catalog.artwork(url),
        };
        let Some(image) = image else {
            if let CoverRef::Cached(path) = cover
                && app.cover_failed(path)
            {
                // Could not be read: asking again would read the disk on every frame.
                return Cover::Missing;
            }
            // Not loaded yet (Flacora itself drops a second request for the same cover).
            self.wanted.push(match cover {
                CoverRef::Cached(path) => Wanted::Cached(path.to_owned()),
                CoverRef::Catalog(url) => Wanted::Catalog(url.to_owned()),
            });
            return Cover::Loading;
        };
        if image.error().is_some() {
            return Cover::Missing;
        }
        let Some(pixels) = image
            .pixels()
            .to_rgba()
            .and_then(|(width, height, rgba)| texture_image(width, height, rgba))
        else {
            return Cover::Loading;
        };
        let texture = ctx.load_texture(format!("flacora-{key}"), pixels, TextureOptions::LINEAR);
        let shown = Cover::Ready(SizedTexture::from_handle(&texture));
        self.textures.insert(key.to_owned(), (texture, frame));
        if let CoverRef::Cached(path) = cover {
            self.made.push(path.to_owned());
        }
        self.evict(frame);
        shown
    }

    /// Drops the least recently drawn textures over [`TEXTURE_LIMIT`]. One drawn in `frame`
    /// stays: Flacora's decoded copy is already let go, so it could not be made again.
    fn evict(&mut self, frame: u64) {
        while self.textures.len() > TEXTURE_LIMIT {
            let oldest = self
                .textures
                .iter()
                .filter(|(_, (_, drawn))| *drawn < frame)
                .min_by_key(|(_, (_, drawn))| *drawn)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else {
                break;
            };
            self.textures.remove(&oldest);
        }
    }

    /// Drops every texture; they are made again when drawn.
    fn clear(&mut self) {
        self.textures.clear();
    }
}

/// Rune's decoded pixels as an egui image no larger than [`TEXTURE_SIDE`].
fn texture_image(width: u32, height: u32, rgba: Vec<u8>) -> Option<ColorImage> {
    if width == 0 || height == 0 || rgba.len() != width as usize * height as usize * 4 {
        return None;
    }
    let longest = width.max(height);
    if longest <= TEXTURE_SIDE {
        return Some(ColorImage::from_rgba_unmultiplied(
            [width as usize, height as usize],
            &rgba,
        ));
    }
    let scaled =
        |side: u32| (u64::from(side) * u64::from(TEXTURE_SIDE) / u64::from(longest)) as u32;
    let full = image::RgbaImage::from_raw(width, height, rgba)?;
    let small = image::imageops::thumbnail(&full, scaled(width).max(1), scaled(height).max(1));
    Some(ColorImage::from_rgba_unmultiplied(
        [small.width() as usize, small.height() as usize],
        small.as_raw(),
    ))
}

/// The host state not owned by Flacora itself: egui textures, dialogs and what the page asks
/// the player for.
pub struct FlacoraState {
    pub app: App,
    clock: f64,
    last_poll: Option<Instant>,
    picker: Option<Picker>,
    covers: Covers,
    /// Whether the page was drawn in the last frame.
    visible: bool,
    /// When the page was last hidden, while its cover textures are still kept.
    hidden_since: Option<Instant>,
    library_confirm_clear: bool,
    /// The kind of catalog results shown; all of them when `None`.
    catalog_kind: Option<CatalogKind>,
    /// The title of the album or playlist whose tracks the catalog is listing, to queue them
    /// all once they are known.
    collecting: Option<String>,
    /// The extensions whose quality choice was looked at (see [`best_quality_picks`]).
    quality_seen: BTreeSet<String>,
    /// Files to play in RustMusic, asked for by the page.
    play_files: Vec<PathBuf>,
    /// A download landed since the player last looked.
    pub(crate) music_changed: bool,
    /// The thread preparing Flacora's data folder, and the waker to connect Flacora with once
    /// it is done.
    preparing: Option<(JoinHandle<()>, flacora::app::Waker)>,
}

impl FlacoraState {
    /// Flacora with its data in `home` (Flacora's usual folder when `None`). A `home` is
    /// prepared first on a thread of its own (see [`flacora_setup::prepare`]): the old data
    /// copied from `import`, the default settings, the `bundled` extensions. Flacora loads once
    /// that is done, and the player does not wait for it.
    pub fn new(
        ctx: &egui::Context,
        home: Option<PathBuf>,
        import: Option<PathBuf>,
        bundled: BundledExtensions,
        music_folder: Option<PathBuf>,
    ) -> Self {
        let mut app = App::default();
        // Many users never open the page: no cover is read before it is.
        app.defer_covers();
        let repaint = ctx.clone();
        let waker: flacora::app::Waker = std::sync::Arc::new(move || repaint.request_repaint());
        let mut preparing = None;
        if let Some(home) = home {
            app.paths.root = home.clone();
            let setup = Setup {
                home,
                import,
                bundled,
                music_folder: music_folder.clone(),
            };
            let fallback = setup.clone();
            let done = waker.clone();
            let spawned = std::thread::Builder::new()
                .name("flacora-setup".to_owned())
                .spawn(move || {
                    flacora_setup::prepare(&setup);
                    done();
                });
            match spawned {
                Ok(task) => preparing = Some((task, waker.clone())),
                Err(error) => {
                    log::warn!("no thread to prepare Flacora's data folder: {error}");
                    flacora_setup::prepare(&fallback);
                }
            }
        }
        if preparing.is_none() {
            app.connect(waker);
        }
        app.sync_music_folder(music_folder);
        Self {
            app,
            clock: 0.0,
            last_poll: None,
            picker: None,
            covers: Covers::default(),
            visible: false,
            hidden_since: None,
            library_confirm_clear: false,
            catalog_kind: None,
            collecting: None,
            quality_seen: BTreeSet::new(),
            play_files: Vec::new(),
            music_changed: false,
            preparing,
        }
    }

    /// The section shown: the engine's own page.
    pub fn section(&self) -> Section {
        Section::of(self.app.page)
    }

    /// Takes what Flacora's threads sent since the last frame, and the answer of an open
    /// dialog.
    pub fn poll(&mut self, ctx: &egui::Context) {
        if self
            .preparing
            .as_ref()
            .is_some_and(|(task, _)| task.is_finished())
            && let Some((task, waker)) = self.preparing.take()
        {
            if task.join().is_err() {
                log::warn!("preparing Flacora's data folder failed");
            }
            self.app.connect(waker);
        }
        let now = Instant::now();
        self.clock += now
            .duration_since(self.last_poll.unwrap_or(now))
            .as_secs_f64()
            .min(0.25);
        self.last_poll = Some(now);
        let mut tx = flacora::app::Tx::default();
        // The history as it is loaded at the start is not a download.
        let before = self.app.loaded.then(|| newest(&self.app));
        self.app.drain_with(self.clock, &mut tx);
        if let Some((count, date)) = before {
            let (count_now, date_now) = newest(&self.app);
            self.music_changed |= count_now > count || date_now > date;
        }
        self.prefer_best_quality();
        if let Some(wait) = self.app.watch_jobs(now) {
            ctx.request_repaint_after(wait);
        }
        if let Some(title) = &self.collecting
            && collection_step(&mut self.app, title)
        {
            self.collecting = None;
        }
        self.app.tick_notifications(self.clock, &mut tx);
        if self.app.notice.is_some() || self.app.info.is_some() {
            ctx.request_repaint_after(NOTICE_TICK);
        }
        self.take_picked();
        self.trim_covers(ctx, now);
    }

    /// Lets go of Flacora's copy of the covers made into textures, and drops the textures once
    /// the page has been hidden for [`TEXTURES_KEPT_HIDDEN`].
    fn trim_covers(&mut self, ctx: &egui::Context, now: Instant) {
        for path in std::mem::take(&mut self.covers.made) {
            self.app.forget_image(&path);
        }
        let Some(hidden_since) = self.hidden_since else {
            return;
        };
        let hidden = now.duration_since(hidden_since);
        if hidden >= TEXTURES_KEPT_HIDDEN {
            self.covers.clear();
            self.hidden_since = None;
        } else {
            // One frame then, to drop them even if nothing else redraws.
            ctx.request_repaint_after(TEXTURES_KEPT_HIDDEN.saturating_sub(hidden));
        }
    }

    /// Acts on the answer of the native dialog, once it has one. Looking is a short check
    /// that never waits.
    fn take_picked(&mut self) {
        if !self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.task.is_finished())
        {
            return;
        }
        let Some(picker) = self.picker.take() else {
            return;
        };
        let Ok(paths) = picker.task.join() else {
            return;
        };
        match picker.kind {
            DialogKind::Output => {
                if let Some(path) = paths.into_iter().next() {
                    self.app.set_use_music_folder(false, None);
                    self.app.set_output(path);
                }
            }
            DialogKind::Packages => self.app.install_files(&paths),
            DialogKind::Export => {
                if let Some(path) = paths.into_iter().next() {
                    self.app.export_library_to(path);
                }
            }
        }
    }

    /// Keeps Flacora's download folder on RustMusic's music folder, when it follows it.
    pub(crate) fn sync_music_folder(&mut self, folder: Option<&Path>) {
        if self.app.settings.use_music_folder
            && let Some(folder) = folder
            && self.app.settings.output != folder
        {
            self.app.set_output(folder.to_path_buf());
        }
    }

    /// Tells whether the page is shown in this frame. The files of the history are looked at
    /// again when the page opens on it (not at every frame: each look reads the disk and wakes
    /// the window when it is done).
    pub(crate) fn set_visible(&mut self, visible: bool) {
        if visible && !self.visible && self.section() == Section::Library {
            self.app.refresh_library_files();
        }
        if visible {
            // The first opening lets the covers load; later ones change nothing.
            self.app.resume_covers();
            self.hidden_since = None;
        } else if self.visible {
            self.hidden_since = Some(Instant::now());
        }
        self.visible = visible;
    }

    /// Makes the best quality the choice of each extension the user never chose a quality
    /// for, once per extension: downloads are as good as the service has them unless the user
    /// says otherwise (the choice shows, and can be changed, where links are pasted and in the
    /// extension's options).
    fn prefer_best_quality(&mut self) {
        if !self.app.loaded {
            return;
        }
        let new: Vec<(String, Vec<(String, usize)>)> = self
            .app
            .installed
            .iter()
            .filter(|extension| !self.quality_seen.contains(&extension.manifest.id))
            .map(|extension| {
                let picks = best_quality_picks(extension, &self.app.settings.options);
                (extension.manifest.id.clone(), picks)
            })
            .collect();
        for (id, picks) in new {
            for (option, choice) in picks {
                self.app.set_pick(&id, &option, choice);
            }
            self.quality_seen.insert(id);
        }
    }

    /// Downloads every track of an album or a playlist of the catalog: the catalog lists its
    /// tracks (it opens it, as a click on its row does), and [`collection_step`] queues them
    /// once they are all known.
    fn download_collection(&mut self, address: String, title: String) {
        self.app.open_catalog(address, true);
        // When the catalog could not start, it says why and there is nothing to wait for.
        self.collecting = self.app.catalog.busy().then_some(title);
    }

    fn select(&mut self, section: Section) {
        self.app.page = section.page();
        self.app.dismiss_page_overlays();
        self.library_confirm_clear = false;
        if section == Section::Library {
            self.app.refresh_library_files();
        }
    }

    fn choose_folder(&mut self) {
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Save Downloads To")
            .set_directory(self.app.settings.output.clone())
            .pick_folder();
        self.spawn_picker(DialogKind::Output, move || {
            flacora::app::block_on(dialog)
                .map(|folder| vec![folder.path().to_path_buf()])
                .unwrap_or_default()
        });
    }

    fn choose_packages(&mut self) {
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Select Extension Packages")
            .add_filter("Extension Packages (*.fext)", &[store::PACKAGE])
            .pick_files();
        self.spawn_picker(DialogKind::Packages, move || {
            flacora::app::block_on(dialog)
                .into_iter()
                .flatten()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
    }

    fn export_library(&mut self) {
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Export Library")
            .set_directory(self.app.settings.output.clone())
            .set_file_name("flacora-library.csv")
            .add_filter("CSV Spreadsheet (*.csv)", &["csv"])
            .add_filter("JSON (*.json)", &["json"])
            .save_file();
        self.spawn_picker(DialogKind::Export, move || {
            flacora::app::block_on(dialog)
                .map(|file| vec![file.path().to_path_buf()])
                .unwrap_or_default()
        });
    }

    /// Opens a native dialog on a thread of its own; one at a time.
    fn spawn_picker(
        &mut self,
        kind: DialogKind,
        work: impl FnOnce() -> Vec<PathBuf> + Send + 'static,
    ) {
        if self.picker.is_some() {
            return;
        }
        match std::thread::Builder::new()
            .name("rustmusic-flacora-picker".into())
            .spawn(work)
        {
            Ok(task) => self.picker = Some(Picker { kind, task }),
            Err(error) => log::warn!("no thread for Flacora's file dialog: {error}"),
        }
    }
}

/// The choices to save for an extension so that it downloads the best quality there is of each
/// track: the best of its `quality` option, and the `fallback` that takes the next best when a
/// track is not there in that one. An option that `saved` (by `<extension>/<option>`) has a
/// choice for is left as it is: that one is the user's. Packages that do not say what their
/// choices stand for list them from the lowest to the best.
fn best_quality_picks(
    extension: &Installed,
    saved: &BTreeMap<String, String>,
) -> Vec<(String, usize)> {
    let manifest = &extension.manifest;
    let unset = |key: &str| !saved.contains_key(&format!("{}/{key}", manifest.id));
    let pick = |key: &str, best: fn(&ExtOption) -> Option<usize>| {
        let option = manifest.options.iter().find(|option| option.key == key)?;
        let last = option.choices.len().checked_sub(1)?;
        unset(key).then(|| (key.to_owned(), best(option).unwrap_or(last)))
    };
    let quality = pick("quality", ExtOption::best_quality);
    let fallback = pick("fallback", ExtOption::lower_quality_allowed);
    quality.into_iter().chain(fallback).collect()
}

/// Goes on with the download of the album or playlist `title`, which the catalog was asked to
/// list: asks for the rest of a long list, then queues every track and goes back to where the
/// user was. Returns whether it is over (also when the catalog failed: it says so itself).
fn collection_step(app: &mut App, title: &str) -> bool {
    if app.catalog.busy() {
        return false;
    }
    if app.catalog.error.is_some() {
        return true;
    }
    let Some(result) = &app.catalog.result else {
        return true;
    };
    if result.next.is_some() {
        app.catalog_more();
        // Over when the rest could not be asked for.
        return !app.catalog.busy();
    }
    let tracks: Vec<(String, String)> = result
        .items
        .iter()
        .filter(|item| item.kind == CatalogKind::Track)
        .map(|item| (item.url.clone(), item.title.clone()))
        .collect();
    if tracks.is_empty() {
        app.warn(format!("No tracks were found in \u{201c}{title}\u{201d}."));
        return true;
    }
    let before = app.jobs.len();
    let all = tracks.len();
    // Said once below, not once for each track.
    let new: Vec<(String, String)> = tracks
        .into_iter()
        .filter(|(address, _)| !app.is_already_queued(address))
        .collect();
    if new.is_empty() {
        app.warn(format!(
            "\u{201c}{title}\u{201d} is already in the queue ({all} {}).",
            if all == 1 { "track" } else { "tracks" }
        ));
        app.catalog.back();
        return true;
    }
    for (address, name) in new {
        app.quick_queue_catalog_track(address, name);
    }
    // When nothing could be queued, the engine's own warning says why.
    let queued = app.jobs.len() - before;
    if queued > 0 {
        let tracks = if queued == 1 { "track" } else { "tracks" };
        app.success(format!(
            "Queued {queued} {tracks} of \u{201c}{title}\u{201d} for download"
        ));
        app.catalog.back();
    }
    true
}

/// The number of downloads in the history and the date of the newest: both only grow when a
/// download lands.
fn newest(app: &App) -> (usize, u64) {
    (
        app.history.len(),
        app.history.first().map_or(0, |entry| entry.date),
    )
}

impl PlayerApp {
    pub(crate) fn flacora_page(&mut self, ui: &mut Ui) {
        self.flacora.tabs(ui);
        ui.add_space(12.0);
        let (reach, padding) = self.page_reach();
        let music_folder = self.settings.music_folder.as_deref();
        let flacora = &mut self.flacora;
        let scrolled = widgets::edge_scroll(ui, reach, padding, |ui, margin| {
            ScrollArea::vertical()
                // Each section keeps its own place.
                .id_salt(("flacora-page", flacora.section()))
                .auto_shrink([false, false])
                .content_margin(margin)
                .show(ui, |ui| flacora.show(ui, music_folder))
        });
        self.page_scroll_rect = Some(scrolled.inner_rect);
        self.flacora_play_files();
    }

    /// Plays in RustMusic the files the page asked for.
    fn flacora_play_files(&mut self) {
        if self.flacora.play_files.is_empty() {
            return;
        }
        let mut tracks = Vec::new();
        for path in std::mem::take(&mut self.flacora.play_files) {
            match rustmusic_core::library::read_info(&path) {
                Ok(info) => {
                    let size = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
                    tracks.push(std::sync::Arc::new(rustmusic_core::library::track_from(
                        &path, size, &info,
                    )));
                }
                Err(error) => self.notify(format!("Could not play {}: {error}", path.display())),
            }
        }
        if !tracks.is_empty() {
            self.playback.play_list(tracks, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flacora::jobs::Status;
    use flacora::runner::{JobEvent, JobHandle};

    fn extension(manifest: serde_json::Value) -> Installed {
        Installed {
            manifest: serde_json::from_value(manifest).unwrap(),
            dir: PathBuf::new(),
        }
    }

    #[test]
    fn the_best_quality_is_chosen_until_the_user_chooses() {
        let downloader = extension(serde_json::json!({
            "id": "odskyler", "name": "Odskyler", "version": "1.0.2", "executable": {}, "args": [],
            "options": [
                {"key": "quality", "label": "Quality", "default": "lossless", "args": [],
                 "choices": [{"value": "lossless", "label": "Lossless 16-bit"},
                             {"value": "hires", "label": "Hi-Res 24-bit"}]},
                {"key": "fallback", "label": "Hi-Res Fallback", "default": "off", "args": [],
                 "choices": [{"value": "off", "label": "Off"},
                             {"value": "cd", "label": "Allow CD FLAC"}]},
                {"key": "region", "label": "Server", "args": [],
                 "choices": [{"value": "us", "label": "USA"}, {"value": "eu", "label": "Europe"}]}
            ]
        }));
        let mut saved = BTreeMap::new();
        // The best quality, and the next best when it is not there; other options are left.
        assert_eq!(
            best_quality_picks(&downloader, &saved),
            [("quality".to_owned(), 1), ("fallback".to_owned(), 1)]
        );
        // A fallback the user chose stays.
        saved.insert("odskyler/fallback".to_owned(), "off".to_owned());
        assert_eq!(
            best_quality_picks(&downloader, &saved),
            [("quality".to_owned(), 1)]
        );
        // So does a quality the user chose; the next best is still taken when it is missing.
        saved.clear();
        saved.insert("odskyler/quality".to_owned(), "hires".to_owned());
        assert_eq!(
            best_quality_picks(&downloader, &saved),
            [("fallback".to_owned(), 1)]
        );
        saved.insert("odskyler/fallback".to_owned(), "off".to_owned());
        assert!(best_quality_picks(&downloader, &saved).is_empty());

        // The best is not always listed last.
        let named = extension(serde_json::json!({
            "id": "demeter", "name": "Demeter", "version": "1.0.1", "executable": {}, "args": [],
            "options": [{"key": "quality", "label": "FLAC Quality", "args": [], "choices": [
                {"value": "best", "label": "Best Available", "audio_quality": "best"},
                {"value": "cd", "label": "CD 16-bit", "audio_quality": "cd"},
                {"value": "hires", "label": "Hi-Res 24-bit", "audio_quality": "hires"}
            ]}]
        }));
        assert_eq!(
            best_quality_picks(&named, &BTreeMap::new()),
            [("quality".to_owned(), 0)]
        );

        // An extension with no quality to choose.
        let plain = extension(serde_json::json!({
            "id": "lucida", "name": "Lucida", "version": "1.0.4", "executable": {}, "args": []
        }));
        assert!(best_quality_picks(&plain, &BTreeMap::new()).is_empty());
    }

    /// A download that ends with this error, for an extension with these options.
    fn failed_download(options: serde_json::Value, picked: &str, error: &str) -> App {
        // An engine that is not connected: nothing runs and nothing goes online.
        let mut app = App::default();
        app.installed = vec![extension(serde_json::json!({
            "id": "artemis", "name": "Artemis", "version": "1.0.6", "kind": "downloader",
            "hosts": ["qobuz.com"], "executable": {}, "args": [], "options": options
        }))];
        app.settings
            .options
            .insert("artemis/quality".to_owned(), picked.to_owned());
        app.quick_queue_catalog_track(
            "https://open.qobuz.com/track/1".to_owned(),
            "Au DD".to_owned(),
        );
        fail(&mut app, error);
        app
    }

    fn fail(app: &mut App, error: &str) {
        let job = app.jobs.first_mut().unwrap();
        job.status = Status::Running;
        job.handle = Some(JobHandle::detached());
        let id = job.id;
        app.job_event(id, JobEvent::Line(error.to_owned()));
        app.job_event(id, JobEvent::Exit(Ok(1)));
    }

    #[test]
    fn a_quality_that_is_missing_falls_back_to_the_next_best() {
        let quality = serde_json::json!({
            "key": "quality", "label": "FLAC Quality", "args": ["--quality", "{value}"], "choices": [
                {"value": "best", "label": "Best", "audio_quality": "best"},
                {"value": "cd", "label": "CD 16-bit", "audio_quality": "cd"},
                {"value": "hires", "label": "Hi-Res", "audio_quality": "hires"}
            ]
        });
        let missing = r#"@flacora {"event":"error","code":"quality_unavailable","message":"Qobuz does not list it."}"#;
        let mut app = failed_download(serde_json::json!([quality]), "best", missing);
        assert_eq!(app.jobs[0].status, Status::Queued);
        assert_eq!(app.jobs[0].picks, [2], "Hi-Res after the best");
        fail(&mut app, "Error: Hi-Res is not available for this track");
        assert_eq!(app.jobs[0].status, Status::Queued);
        assert_eq!(app.jobs[0].picks, [1], "then CD");
        fail(&mut app, "Error: FLAC is not available for this track");
        assert!(
            matches!(&app.jobs[0].status, Status::Failed(why) if why.contains("FLAC is not")),
            "nothing lower is left"
        );
        // What the user picked for the next downloads is not touched.
        assert_eq!(app.settings.options["artemis/quality"], "best");

        // Any other failure stays one.
        let app = failed_download(
            serde_json::json!([quality]),
            "hires",
            "Error: Too many requests",
        );
        assert!(matches!(app.jobs[0].status, Status::Failed(_)));

        // An extension with its own switch, turned off by the user.
        let switch = serde_json::json!({
            "key": "fallback", "label": "Hi-Res Fallback", "default": "off", "args": [], "choices": [
                {"value": "off", "label": "Off", "allow_lower_quality": false},
                {"value": "cd", "label": "Allow CD FLAC", "allow_lower_quality": true}
            ]
        });
        let app = failed_download(serde_json::json!([quality, switch]), "hires", missing);
        assert!(matches!(app.jobs[0].status, Status::Failed(_)));
    }

    #[test]
    fn retrying_uses_the_options_as_they_are_now() {
        let quality = serde_json::json!({
            "key": "quality", "label": "Quality", "args": [], "choices": [
                {"value": "cd", "label": "CD"}, {"value": "hires", "label": "Hi-Res"}
            ]
        });
        let mut app = failed_download(serde_json::json!([quality]), "hires", "Error: Busy");
        assert_eq!(app.jobs[0].picks, [1]);
        app.retry_failed_jobs();
        assert_eq!(app.jobs[0].status, Status::Queued);
        assert!(app.jobs[0].picks.is_empty(), "read again when it starts");
    }

    #[test]
    fn an_album_is_queued_whole_once_its_tracks_are_listed() {
        // An engine that is not connected: nothing runs and nothing goes online.
        let mut app = App::default();
        app.installed = vec![extension(serde_json::json!({
            "id": "lucida", "name": "Lucida", "version": "1.0.4", "kind": "downloader",
            "hosts": ["tidal.com"], "executable": {}, "args": []
        }))];
        let item = |kind: &str, title: &str, id: u32| -> flacora::catalog::Item {
            serde_json::from_value(serde_json::json!({
                "kind": kind, "title": title,
                "url": format!("https://tidal.com/browse/{kind}/{id}"),
            }))
            .unwrap()
        };
        app.catalog.result = Some(flacora::catalog::ResultPage {
            title: "Northern Lights".to_owned(),
            note: String::new(),
            items: vec![
                item("track", "Polar Night", 1),
                item("track", "Glass Harbour", 2),
                item("artist", "Aurora Fields", 3),
                item("track", "Snowfield", 4),
            ],
            next: None,
            artwork: None,
            sections: Vec::new(),
        });

        assert!(collection_step(&mut app, "Northern Lights"));
        let queued: Vec<_> = app.jobs.iter().map(|job| job.title.as_deref()).collect();
        assert_eq!(
            queued,
            [
                Some("Polar Night"),
                Some("Glass Harbour"),
                Some("Snowfield")
            ]
        );
        assert_eq!(
            app.info.as_ref().map(|notice| notice.message.as_str()),
            Some("Queued 3 tracks of \u{201c}Northern Lights\u{201d} for download")
        );

        // A list with no track in it queues nothing and says so.
        let mut app = App::default();
        app.catalog.result = Some(flacora::catalog::ResultPage {
            title: "Aurora Fields".to_owned(),
            note: String::new(),
            items: vec![item("album", "Northern Lights", 5)],
            next: None,
            artwork: None,
            sections: Vec::new(),
        });
        assert!(collection_step(&mut app, "Aurora Fields"));
        assert!(app.jobs.is_empty());
        assert!(app.notice.is_some());

        // Nothing listed (the catalog failed and said so): over, with nothing queued.
        let mut app = App::default();
        assert!(collection_step(&mut app, "Nothing"));
        assert!(app.jobs.is_empty());
    }

    #[test]
    fn flacora_covers_wait_for_the_page_and_are_let_go_once_textures() {
        let mut app = App::default();
        app.images(std::sync::Arc::new(|| {}));
        let png = crate::fixture::cover_bytes(100.0, 0, 50, image::ImageFormat::Png).unwrap();
        app.defer_covers();
        app.load_image("a.png".to_owned(), png.clone());
        assert!(app.images.is_empty(), "nothing before the page opens");
        app.resume_covers();
        app.load_image("a.png".to_owned(), png);
        let image = app.images.get("a.png").unwrap().clone();
        image.wait().unwrap();
        let [width, height] = image.size().unwrap();
        assert!(width.max(height) <= App::IMAGE_SIDE as u32, "decoded small");
        app.forget_image("a.png");
        assert!(app.images.is_empty());
    }

    #[test]
    fn large_covers_become_small_textures() {
        let pixels = vec![200_u8; 600 * 300 * 4];
        let small = texture_image(600, 300, pixels).unwrap();
        assert_eq!(
            [small.width(), small.height()],
            [TEXTURE_SIDE as usize, TEXTURE_SIDE as usize / 2]
        );
        let kept = texture_image(64, 64, vec![9_u8; 64 * 64 * 4]).unwrap();
        assert_eq!([kept.width(), kept.height()], [64, 64]);
        // Pixels that do not match the size are refused, not drawn.
        assert!(texture_image(64, 64, vec![0_u8; 16]).is_none());
        assert!(texture_image(0, 64, Vec::new()).is_none());
    }

    #[test]
    fn an_unreadable_history_cover_is_not_asked_for_again() {
        let ctx = egui::Context::default();
        let mut app = App::default();
        let mut covers = Covers::default();
        let cover = Some(CoverRef::Cached("gone.jpg"));
        assert!(matches!(covers.get(&ctx, &app, cover), Cover::Loading));
        assert_eq!(covers.wanted.len(), 1);
        covers.wanted.clear();

        app.cover_unreadable("gone.jpg".to_owned());
        assert!(matches!(covers.get(&ctx, &app, cover), Cover::Missing));
        assert!(covers.wanted.is_empty(), "no new read");

        // Forgotten: asked for again.
        app.forget_image("gone.jpg");
        assert!(matches!(covers.get(&ctx, &app, cover), Cover::Loading));

        // Bounded.
        for n in 0..App::COVER_FAILED_LIMIT + 10 {
            app.cover_unreadable(format!("{n}.jpg"));
        }
        assert!(!app.cover_failed("0.jpg"));
        assert!(app.cover_failed(&format!("{}.jpg", App::COVER_FAILED_LIMIT + 9)));
    }

    #[test]
    fn textures_are_dropped_least_recently_drawn_first_and_never_this_frame() {
        let ctx = egui::Context::default();
        let mut covers = Covers::default();
        let texture = |name: &str| {
            ctx.load_texture(
                name,
                ColorImage::filled([1, 1], egui::Color32::RED),
                TextureOptions::LINEAR,
            )
        };
        for n in 0..TEXTURE_LIMIT {
            covers
                .textures
                .insert(format!("{n}"), (texture("t"), n as u64));
        }
        // The oldest is drawn again, so the next oldest goes.
        if let Some((_, drawn)) = covers.textures.get_mut("0") {
            *drawn = 1000;
        }
        covers
            .textures
            .insert("new".to_owned(), (texture("t"), 1000));
        covers.evict(1000);
        assert_eq!(covers.textures.len(), TEXTURE_LIMIT);
        assert!(covers.textures.contains_key("0"));
        assert!(!covers.textures.contains_key("1"));

        // All drawn this frame: none is dropped, even over the limit.
        for (_, drawn) in covers.textures.values_mut() {
            *drawn = 2000;
        }
        covers
            .textures
            .insert("more".to_owned(), (texture("t"), 2000));
        covers.evict(2000);
        assert_eq!(covers.textures.len(), TEXTURE_LIMIT + 1);
    }
}
