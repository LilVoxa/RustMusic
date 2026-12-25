//! The application: its state, what happens on each frame, and the layout of the window.
//! The pages are drawn in [`crate::pages`], the floating player and the queue in
//! [`crate::bar`].

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Id, Key, Modifiers, PointerButton, Popup, TextureHandle};
use rustmusic_core::grouping::{Library, SearchResult};
use rustmusic_core::library::{TAG_CACHE_CAPACITY, TagCache};
use rustmusic_core::models::{Album, Artist, Track};

use crate::audio::Repaint;
use crate::cover_store::CoverStore;
use crate::covers::{AddressQuery, CoverCache};
use crate::discord::covers::{self as discord_covers, CoverAddresses, Known};
use crate::discord::hold::Hold;
use crate::discord::{Activity, LOGO_URL, Presence, PresenceStatus};
use crate::folder_picker::{FolderPicker, PickerOutcome};
use crate::glass;
use crate::history::{self, Heard, Listening, PlayHistory};
use crate::loader::{LoadedLibrary, Loader, LoaderEvent};
use crate::media::{self, MediaCommand, NowPlaying, SystemMediaControls};
use crate::pages::track_cover_key;
use crate::playback::{AudioOutput, Playback};
use crate::queue::Rng;
use crate::session::{self, Save, SaveSchedule, SavedQueue};
use crate::settings::{AppPaths, Settings, Theme};
use crate::sidebar::SearchFieldGeometry;
use crate::tabs::{MAX_TABS, Tabs, View};
use crate::theme;
use crate::titlebar::{self, Action, TabLabel, TitleBar};
use crate::update::state::{RestartSlot, UpdateEvent, UpdateStatus, Updates};
use crate::views::{self, TrackSort};
use crate::watcher::{FolderWatcher, ScanTiming, WatchProblem};
use crate::widgets::{self, Icon};

/// How long a notice stays on screen, in seconds.
const NOTICE_SECONDS: f64 = 6.0;
/// How often the window redraws while music plays: with the pointer on the seek line, where the
/// time shows, and otherwise (the line then moves by a point or two at a time).
const SEEKING_REPAINT: Duration = Duration::from_millis(250);
const PLAYING_REPAINT: Duration = Duration::from_secs(1);
/// The same while another program has the keyboard.
const BACKGROUND_REPAINT: Duration = Duration::from_secs(2);
/// How long the window has been hidden when the memory only drawing needs is given back.
const RESTS_AFTER: Duration = Duration::from_secs(10);
/// Frames drawn one after another when the window opens, where the graphics driver needs it (see
/// [`PlayerApp::settle_driver`]). Between 90 and 150 were enough when measured.
const SETTLING_FRAMES: u32 = 200;
/// The widest texture for text. egui makes it as wide as the graphics card allows, which takes
/// four times the memory and is never filled.
const TEXT_TEXTURE_SIDE: usize = 2048;
/// How long the light behind the page takes to change with the music, in seconds.
const TINT_SECONDS: f32 = 0.6;
/// How long the queue takes to slide in or out, in seconds.
const QUEUE_SECONDS: f32 = 0.24;
/// Albums played lately that the home page shows.
const PLAYED_ALBUMS: usize = 12;

/// The icon of the program, shown on the welcome screen and as the window icon.
pub const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

/// How the application is set up.
pub struct AppOptions {
    pub paths: AppPaths,
    pub output: Box<dyn AudioOutput>,
    /// Use this music folder instead of the one in the settings (the self-test).
    pub music_folder: Option<PathBuf>,
    /// Where the folder chooser opens when no folder is chosen yet.
    pub picker_start: Option<PathBuf>,
    /// When false, nothing is ever looked up online, whatever the settings say (tests).
    pub online_allowed: bool,
    /// Seed of the shuffle order (tests); from the clock when `None`.
    pub shuffle_seed: Option<u64>,
    /// The system's media controls (media keys, the system's media panel), when set up.
    pub media: Option<Box<dyn SystemMediaControls>>,
    /// When the automatic scan asks for scans.
    pub scan_timing: ScanTiming,
    /// Whether new versions may be looked for and installed (the real program only; never the
    /// tests, the self-test or the screenshots, whatever the settings say).
    pub updates_allowed: bool,
    /// Whether the Discord program may be told what is playing (the real program only; never
    /// the tests, the self-test or the screenshots, whatever the settings say).
    pub discord_allowed: bool,
    /// Override Flacora's data folder (tests); [`AppPaths::flacora_folder`] when `None`.
    pub flacora_home: Option<PathBuf>,
    /// The extension packages built into the program, installed into Flacora once each (the
    /// real program; none in the tests, the self-test or the screenshots).
    pub bundled_extensions: crate::flacora_setup::BundledExtensions,
}

impl AppOptions {
    /// The options of the real program.
    pub fn new(output: Box<dyn AudioOutput>) -> Self {
        Self {
            paths: AppPaths::system(),
            output,
            music_folder: None,
            picker_start: None,
            online_allowed: true,
            shuffle_seed: None,
            media: None,
            scan_timing: ScanTiming::default(),
            updates_allowed: true,
            discord_allowed: true,
            flacora_home: None,
            bundled_extensions: &[],
        }
    }
}

/// The page shown in the main area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    /// Shelves of what was added lately: the first page once a library is loaded.
    Home,
    /// The albums, the most recently added first.
    RecentlyAdded,
    Albums,
    Artists,
    Tracks,
    /// Flacora's downloader, catalogs, history and extensions in one page.
    Flacora,
    Settings,
    /// The search field and what it finds.
    Search,
    /// An album, by id.
    Album(String),
    /// An artist, by id.
    Artist(String),
}

/// A list a track can be played from; the rest of it is queued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListId {
    /// The tracks table, in its current order.
    AllTracks,
    /// Every track, the most recently added first (the home page shows the start of it).
    RecentTracks,
    /// The tracks played most often.
    MostPlayed,
    Album(String),
    /// Every track of an artist: their albums, then their tracks without an album.
    Artist(String),
    /// An artist's tracks without an album.
    ArtistLoose(String),
    /// The tracks found by the search.
    Search,
}

/// The library with lookups by id, and the "recently added" orders (newest file first).
pub struct LibraryView {
    pub loaded: LoadedLibrary,
    albums: HashMap<String, usize>,
    artists: HashMap<String, usize>,
    /// Artist indexes by name key, so a row finds its artist without a scan.
    artist_names: HashMap<String, usize>,
    /// The album of each track that has one, in the order of the tracks.
    track_albums: Vec<Option<u32>>,
    /// Album indexes, the album with the newest file first.
    recent_albums: Vec<u32>,
    /// Track indexes, the newest file first.
    recent_tracks: Vec<u32>,
    /// Artists with an album, the one with the newest album first, each with that album
    /// (whose cover is their picture).
    recent_artists: Vec<(usize, usize)>,
    /// The album whose cover is an artist's picture, by artist id.
    artist_pictures: HashMap<String, usize>,
}

/// Indexes of `times`, the newest first; equal times keep their order.
fn newest_first(times: &[SystemTime]) -> Vec<u32> {
    let mut order: Vec<(Reverse<SystemTime>, u32)> =
        times.iter().copied().map(Reverse).zip(0..).collect();
    order.sort_unstable();
    order.into_iter().map(|(_, index)| index).collect()
}

/// The place of the track of this path. Libraries hold their tracks in the order of the paths.
fn place_of(library: &Library, path: &str) -> Option<usize> {
    library
        .tracks
        .binary_search_by(|track| track.path.as_str().cmp(path))
        .ok()
}

impl LibraryView {
    pub fn new(loaded: LoadedLibrary) -> Self {
        let library = &loaded.library;
        let albums: HashMap<String, usize> = library
            .albums
            .iter()
            .enumerate()
            .map(|(index, album)| (album.id.clone(), index))
            .collect();
        let artists = library
            .artists
            .iter()
            .enumerate()
            .map(|(index, artist)| (artist.id.clone(), index))
            .collect();
        let mut artist_names = HashMap::new();
        for (index, artist) in library.artists.iter().enumerate() {
            // The first artist with a name wins, as a scan in order would find.
            artist_names
                .entry(rustmusic_core::grouping::artist_key(&artist.name))
                .or_insert(index);
        }
        let mut track_albums = vec![None; library.tracks.len()];
        for (index, album) in (0..).zip(&library.albums) {
            for track in &album.tracks {
                if let Some(slot) =
                    place_of(library, &track.path).and_then(|place| track_albums.get_mut(place))
                {
                    *slot = Some(index);
                }
            }
        }

        // When a file was added: its modification time; unknown times count as the oldest.
        let added = |track: &Arc<Track>| track.modified.unwrap_or(UNIX_EPOCH);
        let track_times: Vec<SystemTime> = library.tracks.iter().map(added).collect();
        let album_times: Vec<SystemTime> = library
            .albums
            .iter()
            .map(|album| album.tracks.iter().map(added).max().unwrap_or(UNIX_EPOCH))
            .collect();
        let recent_tracks = newest_first(&track_times);
        let recent_albums = newest_first(&album_times);

        // An artist's picture is the cover of their most recently added album.
        let rank: HashMap<usize, usize> = recent_albums
            .iter()
            .enumerate()
            .map(|(rank, &album)| (album as usize, rank))
            .collect();
        let mut ranked: Vec<(usize, usize, usize)> = library
            .artists
            .iter()
            .enumerate()
            .filter_map(|(index, artist)| {
                artist
                    .albums
                    .iter()
                    .filter_map(|album| albums.get(&album.id).copied())
                    .filter_map(|album| Some((*rank.get(&album)?, album)))
                    .min()
                    .map(|(rank, album)| (rank, index, album))
            })
            .collect();
        ranked.sort_unstable();
        let artist_pictures = ranked
            .iter()
            .filter_map(|&(_, artist, album)| {
                Some((library.artists.get(artist)?.id.clone(), album))
            })
            .collect();
        let recent_artists = ranked
            .into_iter()
            .map(|(_, artist, album)| (artist, album))
            .collect();
        Self {
            albums,
            artists,
            artist_names,
            track_albums,
            recent_albums,
            recent_tracks,
            recent_artists,
            artist_pictures,
            loaded,
        }
    }

    /// The albums, the one with the most recently added file first.
    pub fn recent_albums(&self) -> impl Iterator<Item = &Arc<Album>> {
        self.recent_albums
            .iter()
            .filter_map(|&index| self.loaded.library.albums.get(index as usize))
    }

    /// The tracks, the most recently added first.
    pub fn recent_tracks(&self) -> impl Iterator<Item = &Arc<Track>> {
        self.recent_tracks
            .iter()
            .filter_map(|&index| self.loaded.library.tracks.get(index as usize))
    }

    /// The artists that have an album, the one with the most recently added album first,
    /// each with that album.
    pub fn recent_artists(&self) -> impl Iterator<Item = (&Artist, &Arc<Album>)> {
        self.recent_artists.iter().filter_map(|&(artist, album)| {
            Some((
                &**self.loaded.library.artists.get(artist)?,
                self.loaded.library.albums.get(album)?,
            ))
        })
    }

    /// The album whose cover stands for an artist, if they have one.
    pub fn artist_picture(&self, artist_id: &str) -> Option<&Arc<Album>> {
        self.loaded
            .library
            .albums
            .get(*self.artist_pictures.get(artist_id)?)
    }

    /// The album a track belongs to, if any.
    pub fn album_of(&self, track: &Track) -> Option<&Arc<Album>> {
        self.loaded
            .library
            .albums
            .get(self.album_place(&track.path)?)
    }

    /// The place of the album that the track of this path belongs to.
    fn album_place(&self, path: &str) -> Option<usize> {
        let place = place_of(&self.loaded.library, path)?;
        Some((*self.track_albums.get(place)?)? as usize)
    }

    pub fn album(&self, id: &str) -> Option<&Arc<Album>> {
        self.loaded.library.albums.get(*self.albums.get(id)?)
    }

    pub fn artist(&self, id: &str) -> Option<&Arc<Artist>> {
        self.loaded.library.artists.get(*self.artists.get(id)?)
    }

    /// The artist entry with this name (compared without case), if any.
    pub fn artist_named(&self, name: &str) -> Option<&Arc<Artist>> {
        let index = self
            .artist_names
            .get(&rustmusic_core::grouping::artist_key(name))?;
        self.loaded.library.artists.get(*index)
    }

    pub fn tracks(&self) -> &[Arc<Track>] {
        &self.loaded.library.tracks
    }
}

/// What was played lately and most often, as places in the library.
#[derive(Debug, Default)]
pub(crate) struct Played {
    /// The albums played last, the latest first.
    pub albums: Vec<usize>,
    /// The tracks played most often.
    pub tracks: Vec<usize>,
}

impl Played {
    fn of(plays: &PlayHistory, library: &LibraryView) -> Self {
        if plays.is_empty() {
            return Self::default();
        }
        let mut albums = Vec::new();
        for path in plays.recent() {
            if let Some(album) = library.album_place(path)
                && !albums.contains(&album)
            {
                albums.push(album);
                if albums.len() == PLAYED_ALBUMS {
                    break;
                }
            }
        }
        let tracks = plays
            .most_played()
            .into_iter()
            .filter_map(|path| place_of(&library.loaded.library, path))
            .take(crate::home::MOST_TRACKS)
            .collect();
        Self { albums, tracks }
    }
}

/// The track playing now, as Discord is to be told about it.
struct PlayingForDiscord {
    /// The track's ID.
    track: String,
    /// The key its cover's address is remembered under, when it can be looked up.
    cover_key: Option<String>,
    activity: Activity,
}

/// A short message shown for a few seconds.
pub struct Notice {
    pub text: String,
    pub since: f64,
}

/// The whole application state.
pub struct PlayerApp {
    pub(crate) ctx: egui::Context,
    pub(crate) paths: AppPaths,
    pub(crate) settings: Settings,
    pub(crate) online_allowed: bool,
    pub(crate) picker_start: Option<PathBuf>,
    pub(crate) tags: Arc<TagCache>,
    pub(crate) loader: Option<Loader>,
    pub(crate) progress: Option<(usize, usize)>,
    pub(crate) library: Option<Arc<LibraryView>>,
    pub(crate) welcome_message: Option<String>,
    pub(crate) page: Page,
    /// The pages the back button returns to, the latest last.
    pub(crate) history: Vec<Page>,
    pub(crate) search: String,
    /// The tabs; `page`, `history` and `search` are those of the one on screen.
    pub(crate) tabs: Tabs,
    /// How often each track was played.
    pub(crate) plays: PlayHistory,
    listening: Listening,
    /// What the home page shows of `plays`, and the revision it was made from.
    played: Option<(u64, Arc<Played>)>,
    /// The colour of the light behind the page.
    tint: egui::Color32,
    /// Since when the window has been hidden, and whether the memory for drawing was given
    /// back since.
    hidden_since: Option<Instant>,
    resting: bool,
    /// Frames still to be drawn for the graphics driver to settle.
    settling: u32,
    pub(crate) search_cache: Option<(String, Arc<SearchResult>)>,
    pub(crate) flacora: crate::flacora::FlacoraState,
    pub(crate) track_sort: TrackSort,
    pub(crate) sorted: Option<(TrackSort, Arc<Vec<usize>>)>,
    pub(crate) selection: Option<(ListId, usize)>,
    pub(crate) covers: CoverCache,
    pub(crate) playback: Playback,
    pub(crate) picker: Option<FolderPicker>,
    pub(crate) notices: Vec<Notice>,
    /// Notices from the tick, shown on the next frame drawn.
    pub(crate) pending_notices: Vec<String>,
    pub(crate) show_queue: bool,
    pub(crate) show_skipped: bool,
    /// Whether the window with the licences is open.
    pub(crate) show_licences: bool,
    /// Where the window with the licences was drawn in the last frame, while it is open.
    pub(crate) licences_rect: Option<egui::Rect>,
    /// The player's whole window in the last frame.
    pub(crate) window_rect: Option<egui::Rect>,
    pub(crate) icon: Option<TextureHandle>,
    pub(crate) focus_search: bool,
    pub(crate) seek_drag: Option<f32>,
    pub(crate) enter_pressed: bool,
    pub(crate) media: Option<Box<dyn SystemMediaControls>>,
    /// Watches the music folder for the automatic scan.
    pub(crate) watcher: Option<FolderWatcher>,
    pub(crate) scan_timing: ScanTiming,
    /// A scan was asked for while one was running: run one more when it ends.
    pub(crate) scan_again: bool,
    /// The queue saved at the end of the last run, until the library is known.
    pub(crate) saved_queue: Option<SavedQueue>,
    /// Whether the saved queue was restored (or there was none); the queue is only saved
    /// from then on, so that a start that ends early does not lose it.
    pub(crate) queue_restored: bool,
    pub(crate) save_schedule: SaveSchedule,
    /// The upcoming row being dragged in the queue panel, and where it would go.
    pub(crate) queue_drag: Option<(usize, usize)>,
    /// Where the sidebar was drawn in the last frame, if it was.
    pub(crate) sidebar_rect: Option<egui::Rect>,
    /// Where the queue panel was drawn in the last frame, if it was.
    pub(crate) queue_rect: Option<egui::Rect>,
    /// The page area between the panels, its side margin, and where the page's scroll area
    /// was, in the last frame drawn.
    pub(crate) page_area: Option<egui::Rect>,
    pub(crate) page_margin: f32,
    pub(crate) page_scroll_rect: Option<egui::Rect>,
    /// Where the search field and its parts were drawn in the last frame.
    pub(crate) search_field_geometry: Option<SearchFieldGeometry>,
    /// Where the album page's cover or the artist page's picture was in the last frame.
    pub(crate) detail_picture: Option<egui::Rect>,
    /// Whether the player's seek line was under the pointer (or dragged) in the last frame,
    /// and the label of the player's link under the pointer.
    pub(crate) seek_line_active: bool,
    pub(crate) hovered_player_link: Option<String>,
    /// The connection to Discord, when this run may use it.
    pub(crate) discord: Option<Presence>,
    /// The web addresses of the albums' covers for Discord.
    pub(crate) discord_covers: CoverAddresses,
    /// What Discord was last asked to show (`None` before anything was asked).
    pub(crate) discord_asked: Option<Option<Activity>>,
    /// A status shown instead of the connection's (tests and screenshots).
    pub(crate) discord_status_shown: Option<PresenceStatus>,
    /// The first activity of a track waits a moment for its cover.
    pub(crate) discord_hold: Hold,
    /// The cover asked about for the track playing now.
    pub(crate) discord_cover_key: Option<String>,
    /// Looking for new versions and installing them.
    pub(crate) updates: Updates,
}

impl PlayerApp {
    /// Builds the application on `ctx`: reads the settings, applies the theme and starts
    /// scanning the music folder if one is chosen.
    pub fn new(ctx: &egui::Context, options: AppOptions) -> Self {
        let (mut settings, warning) = match &options.paths.settings_file {
            Some(path) => Settings::load(path),
            None => (Settings::default(), None),
        };
        if let Some(folder) = options.music_folder {
            settings.music_folder = Some(folder);
        }
        theme::apply(ctx, settings.theme);
        glass::set_enabled(ctx, !settings.reduce_transparency);

        let repaint_ctx = ctx.clone();
        let repaint: Repaint = Arc::new(move || repaint_ctx.request_repaint());
        let rng = options.shuffle_seed.map_or_else(Rng::from_time, Rng::new);
        let mut playback = Playback::new(options.output, rng);
        playback.set_volume(settings.volume);
        playback.set_muted(settings.muted);
        playback.set_shuffle(settings.shuffle);
        playback.set_repeat(settings.repeat);

        // Covers found online are kept on disk; never in tests.
        let cover_store = options
            .paths
            .cache_file
            .as_deref()
            .and_then(std::path::Path::parent)
            .filter(|_| options.online_allowed)
            .map(|folder| CoverStore::new(folder.join("covers")));
        // Discord: the connection (the real program only) and the covers' web addresses found
        // before (kept only when covers may be looked up online).
        let discord = options.discord_allowed.then(|| {
            let ctx = ctx.clone();
            Presence::start(
                settings.discord_presence,
                Arc::new(move || ctx.request_repaint()),
            )
        });
        let discord_covers = CoverAddresses::load(
            options
                .paths
                .cache_folder()
                .filter(|_| options.online_allowed)
                .map(|folder| folder.join(discord_covers::FILE)),
        );
        let saved_queue = options
            .paths
            .queue_file
            .as_deref()
            .and_then(SavedQueue::load);
        // The standalone Flacora's data is only copied into RustMusic's own Flacora folder.
        let flacora_import = if options.flacora_home.is_none() {
            options.paths.flacora_import.clone()
        } else {
            None
        };
        let flacora = crate::flacora::FlacoraState::new(
            ctx,
            options
                .flacora_home
                .or_else(|| options.paths.flacora_folder.clone()),
            flacora_import,
            options.bundled_extensions,
            settings.music_folder.clone(),
        );
        // The play counts, next to the settings.
        let plays = PlayHistory::load(
            options
                .paths
                .settings_file
                .as_deref()
                .and_then(std::path::Path::parent)
                .map(|folder| folder.join(history::FILE)),
        );
        let tint = theme::Palette::of(settings.theme).glow;
        let mut app = Self {
            ctx: ctx.clone(),
            paths: options.paths,
            covers: CoverCache::new(
                settings.online && options.online_allowed,
                repaint,
                cover_store,
            ),
            settings,
            online_allowed: options.online_allowed,
            picker_start: options.picker_start,
            tags: Arc::new(TagCache::new(TAG_CACHE_CAPACITY)),
            loader: None,
            progress: None,
            library: None,
            welcome_message: None,
            page: Page::Home,
            history: Vec::new(),
            search: String::new(),
            tabs: Tabs::default(),
            plays,
            listening: Listening::new(),
            played: None,
            tint,
            hidden_since: None,
            resting: false,
            settling: 0,
            search_cache: None,
            flacora,
            track_sort: TrackSort::default(),
            sorted: None,
            selection: None,
            playback,
            picker: None,
            notices: Vec::new(),
            pending_notices: Vec::new(),
            show_queue: false,
            show_skipped: false,
            show_licences: false,
            licences_rect: None,
            window_rect: None,
            icon: load_icon(ctx),
            focus_search: false,
            seek_drag: None,
            enter_pressed: false,
            media: options.media,
            watcher: None,
            scan_timing: options.scan_timing,
            scan_again: false,
            saved_queue,
            queue_restored: false,
            save_schedule: SaveSchedule::default(),
            queue_drag: None,
            sidebar_rect: None,
            queue_rect: None,
            page_area: None,
            page_margin: 0.0,
            page_scroll_rect: None,
            search_field_geometry: None,
            detail_picture: None,
            seek_line_active: false,
            hovered_player_link: None,
            discord,
            discord_covers,
            discord_asked: None,
            discord_status_shown: None,
            discord_hold: Hold::default(),
            discord_cover_key: None,
            updates: Updates::new(options.updates_allowed, Instant::now()),
        };
        if let Some(warning) = warning {
            app.notify(warning);
        }
        if app.settings.music_folder.is_some() {
            app.start_scan(true);
            app.start_watching();
        }
        app
    }

    // ----- Accessors, mostly for tests -----

    /// The interface this application draws into.
    pub fn context(&self) -> &egui::Context {
        &self.ctx
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn playback(&self) -> &Playback {
        &self.playback
    }

    pub fn page(&self) -> &Page {
        &self.page
    }

    /// The loaded library, if any.
    pub fn library(&self) -> Option<&LoadedLibrary> {
        self.library.as_deref().map(|view| &view.loaded)
    }

    /// The loaded library with its lookups and "recently added" orders, if any.
    pub fn library_view(&self) -> Option<&LibraryView> {
        self.library.as_deref()
    }

    /// Whether a scan is running.
    /// Flacora's state (the page, tests and background integration).
    pub fn flacora(&self) -> &crate::flacora::FlacoraState {
        &self.flacora
    }

    /// Flacora's state, to put a queue or a history in it (tests and screenshots).
    pub fn flacora_mut(&mut self) -> &mut crate::flacora::FlacoraState {
        &mut self.flacora
    }

    pub fn is_scanning(&self) -> bool {
        self.loader.is_some()
    }

    /// Whether the music folder is watched for the automatic scan (or scanned on a timer).
    pub fn is_watching(&self) -> bool {
        self.watcher.is_some()
    }

    /// Why the music folder is scanned on a timer instead of being watched, if it is.
    pub fn watch_problem(&self) -> Option<WatchProblem> {
        self.watcher.as_ref().and_then(FolderWatcher::problem)
    }

    /// Number of covers still being looked for.
    pub fn covers_pending(&self) -> usize {
        self.covers.pending()
    }

    /// Number of cover textures held.
    pub fn cover_textures(&self) -> usize {
        self.covers.textures()
    }

    pub fn is_picker_open(&self) -> bool {
        self.picker.is_some()
    }

    /// How the tracks table is sorted.
    pub fn track_sort(&self) -> TrackSort {
        self.track_sort
    }

    pub fn search_text(&self) -> &str {
        &self.search
    }

    /// Replaces the text of the search field (the self-test).
    pub fn set_search_text(&mut self, text: &str) {
        text.clone_into(&mut self.search);
    }

    /// Opens the search page with the search field focused. The page shown stays in the
    /// history, so that Escape goes back to it.
    pub fn open_search(&mut self) {
        self.open(Page::Search);
        self.focus_search = true;
    }

    /// The notices on screen, then those waiting for the next frame drawn.
    pub fn notices(&self) -> Vec<String> {
        self.notices
            .iter()
            .map(|notice| notice.text.clone())
            .chain(self.pending_notices.iter().cloned())
            .collect()
    }

    /// Where updates are: not looked for yet, being looked for or installed, or done.
    pub fn update_status(&self) -> &UpdateStatus {
        self.updates.status()
    }

    /// A sender of update events, as the background check uses (tests inject results).
    pub fn update_sender(&self) -> std::sync::mpsc::Sender<UpdateEvent> {
        self.updates.sender()
    }

    /// Whether the notice saying that a new version is installed is shown.
    pub fn update_notice_visible(&self) -> bool {
        self.updates.notice_visible()
    }

    /// Whether "Restart now" was pressed (the window then closes and [`crate::run`] starts the
    /// new program).
    pub fn restart_requested(&self) -> bool {
        self.updates.restart_requested()
    }

    /// Draws a few seconds of frames as the window opens.
    ///
    /// AMD's driver for Windows keeps a thread of its own spinning, which takes a whole core of
    /// the processor, until a new window has shown a hundred or so. A window that draws only when
    /// something changes, as this one does, would take minutes to get there. Afterwards the
    /// thread stays asleep, also when the window changes its size or was minimised.
    pub fn settle_driver(&mut self) {
        self.settling = SETTLING_FRAMES;
    }

    /// Where [`crate::run`] finds the restart asked for, once the window has closed.
    pub fn set_restart_slot(&mut self, slot: RestartSlot) {
        self.updates.set_restart_slot(slot);
    }

    /// Check now: looks for a new version and installs it, also with automatic updates off.
    pub fn check_for_update(&mut self) {
        let repaint = self.repaint();
        self.updates.check_now(&repaint);
    }

    /// "Restart now": closes the window the normal way (the queue and the settings are saved,
    /// the media controls released); the new program is started once the window has closed.
    pub fn restart_now(&mut self) {
        if self.updates.request_restart() {
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// "Later": hides the notice for this run (the settings still show the state).
    pub fn hide_update_notice(&mut self) {
        self.updates.hide_notice();
    }

    fn repaint(&self) -> Repaint {
        let ctx = self.ctx.clone();
        Arc::new(move || ctx.request_repaint())
    }

    /// Where the sidebar was drawn in the last frame (none on the welcome screen).
    pub fn sidebar_rect(&self) -> Option<egui::Rect> {
        self.sidebar_rect
    }

    /// The page area between the panels in the last frame (none on the welcome screen).
    pub fn page_area(&self) -> Option<egui::Rect> {
        self.page_area
    }

    /// Where the scroll area of the page was in the last frame, if the page has one.
    pub fn page_scroll_rect(&self) -> Option<egui::Rect> {
        self.page_scroll_rect
    }

    /// Where the album page's cover or the artist page's picture was in the last frame, on
    /// those pages.
    pub fn detail_picture(&self) -> Option<egui::Rect> {
        self.detail_picture
    }

    /// Whether the player's seek line was under the pointer (or dragged) in the last frame.
    pub fn seek_line_active(&self) -> bool {
        self.seek_line_active
    }

    /// The label of the player's link (artist or album) under the pointer in the last frame.
    pub fn hovered_player_link(&self) -> Option<&str> {
        self.hovered_player_link.as_deref()
    }

    /// Where the window with the licences was drawn in the last frame, while it is open, and
    /// the player's whole window.
    pub fn licences_geometry(&self) -> Option<(egui::Rect, egui::Rect)> {
        self.licences_rect.zip(self.window_rect)
    }

    /// Where the search field, its magnifier and its text were drawn in the last frame.
    pub fn search_field_geometry(&self) -> Option<SearchFieldGeometry> {
        self.search_field_geometry
    }

    /// Where the queue panel was drawn in the last frame, if it is open.
    pub fn queue_rect(&self) -> Option<egui::Rect> {
        self.queue_rect
    }

    /// Shows or hides the queue panel.
    pub fn set_queue_visible(&mut self, visible: bool) {
        self.show_queue = visible;
    }

    /// Opens a page.
    pub fn open(&mut self, page: Page) {
        if page != self.page {
            let previous = std::mem::replace(&mut self.page, page);
            self.history.push(previous);
            self.selection = None;
        }
    }

    /// Opens one of the main pages (from the sidebar), forgetting the history and what was
    /// searched for.
    pub fn open_root(&mut self, page: Page) {
        if page != Page::Search {
            self.search.clear();
        }
        self.page = page;
        self.history.clear();
        self.selection = None;
    }

    pub fn back(&mut self) {
        if let Some(page) = self.history.pop() {
            // Nothing leads back to the search: its text goes with it.
            if self.page == Page::Search && !self.history.contains(&Page::Search) {
                self.search.clear();
            }
            self.page = page;
            self.selection = None;
        }
    }

    // ----- Tabs -----

    pub fn tabs(&self) -> &Tabs {
        &self.tabs
    }

    /// Changes the tabs, and shows what the one on screen shows afterwards.
    fn with_tabs<R>(&mut self, change: impl FnOnce(&mut Tabs, &mut View) -> R) -> R {
        let mut shown = View {
            page: self.page.clone(),
            history: std::mem::take(&mut self.history),
            search: std::mem::take(&mut self.search),
        };
        let before = self.tabs.active_id();
        let result = change(&mut self.tabs, &mut shown);
        self.page = shown.page;
        self.history = shown.history;
        self.search = shown.search;
        if self.tabs.active_id() != before {
            self.selection = None;
        }
        result
    }

    /// Opens `page` in a new tab, and brings it on screen when `show`.
    pub fn open_tab(&mut self, page: Page, show: bool) {
        if !self.with_tabs(|tabs, shown| tabs.open(page, show, shown)) {
            self.notify(format!("No more than {MAX_TABS} tabs can be open."));
        }
    }

    pub fn select_tab(&mut self, index: usize) {
        self.with_tabs(|tabs, shown| tabs.select(index, shown));
    }

    /// Closes a tab; the last one stays.
    pub fn close_tab(&mut self, index: usize) {
        self.with_tabs(|tabs, shown| tabs.close(index, shown));
    }

    pub fn notify(&mut self, text: impl Into<String>) {
        let since = self.ctx.input(|i| i.time);
        self.notices.push(Notice {
            text: text.into(),
            since,
        });
    }

    // ----- Settings -----

    fn save_settings(&mut self) {
        if let Some(path) = &self.paths.settings_file
            && let Err(error) = self.settings.save(path)
        {
            log::warn!("cannot save the settings to {}: {error}", path.display());
        }
    }

    pub fn set_theme(&mut self, theme: Theme) {
        if self.settings.theme != theme {
            self.settings.theme = theme;
            theme::apply(&self.ctx, theme);
            self.save_settings();
        }
    }

    /// Solid panes instead of glass, or glass again.
    pub fn set_reduce_transparency(&mut self, solid: bool) {
        if self.settings.reduce_transparency != solid {
            self.settings.reduce_transparency = solid;
            glass::set_enabled(&self.ctx, !solid);
            self.save_settings();
        }
    }

    pub fn set_online(&mut self, online: bool) {
        if self.settings.online != online {
            self.settings.online = online;
            self.covers.set_online(online && self.online_allowed);
            self.save_settings();
        }
    }

    pub(crate) fn set_volume(&mut self, volume: f32) {
        self.playback.set_volume(volume);
        self.settings.volume = self.playback.volume();
    }

    /// Saves the volume once the listener lets go of the slider.
    pub(crate) fn commit_volume(&mut self) {
        self.save_settings();
    }

    pub(crate) fn toggle_mute(&mut self) {
        let muted = !self.playback.muted();
        self.playback.set_muted(muted);
        self.settings.muted = muted;
        self.save_settings();
    }

    pub(crate) fn toggle_shuffle(&mut self) {
        let shuffle = !self.playback.shuffle();
        self.playback.set_shuffle(shuffle);
        self.settings.shuffle = shuffle;
        self.save_settings();
    }

    /// Turns the automatic scan on or off.
    pub fn set_auto_scan(&mut self, on: bool) {
        if self.settings.auto_scan != on {
            self.settings.auto_scan = on;
            self.save_settings();
            if on {
                self.start_watching();
            } else {
                self.watcher = None;
            }
        }
    }

    /// Turns Discord Rich Presence on or off; off clears what Discord shows at once.
    pub fn set_discord_presence(&mut self, on: bool) {
        if self.settings.discord_presence != on {
            self.settings.discord_presence = on;
            self.save_settings();
            if let Some(discord) = &self.discord {
                discord.set_enabled(on);
            }
            self.discord_asked = None;
        }
    }

    /// Where the connection to Discord is, for the settings.
    pub fn discord_status(&self) -> PresenceStatus {
        if let Some(shown) = self.discord_status_shown {
            return shown;
        }
        if !self.settings.discord_presence {
            return PresenceStatus::Off;
        }
        self.discord
            .as_ref()
            .map_or(PresenceStatus::NotRunning, Presence::status)
    }

    /// Shows `status` in the settings instead of the connection's (tests and screenshots,
    /// which never connect to Discord).
    pub fn show_discord_status(&mut self, status: Option<PresenceStatus>) {
        self.discord_status_shown = status;
    }

    /// What Discord was last asked to show (also in tests, where nothing is sent).
    pub fn discord_activity(&self) -> Option<&Activity> {
        self.discord_asked.as_ref().and_then(Option::as_ref)
    }

    /// Turns automatic updates on or off.
    pub fn set_auto_update(&mut self, on: bool) {
        if self.settings.auto_update != on {
            self.settings.auto_update = on;
            self.save_settings();
        }
    }

    pub(crate) fn cycle_repeat(&mut self) {
        let repeat = self.playback.repeat().cycled();
        self.playback.set_repeat(repeat);
        self.settings.repeat = repeat;
        self.save_settings();
    }

    // ----- Library -----

    /// Opens the folder chooser.
    pub fn choose_folder(&mut self) {
        let start = self
            .settings
            .music_folder
            .clone()
            .or_else(|| self.picker_start.clone());
        self.picker = Some(FolderPicker::new(&self.ctx, start.as_deref()));
    }

    /// Makes `folder` the music folder and scans it.
    pub fn set_music_folder(&mut self, folder: PathBuf) {
        self.settings.music_folder = Some(folder.clone());
        self.flacora.app.sync_music_folder(Some(folder));
        self.save_settings();
        self.library = None;
        self.search_cache = None;
        self.sorted = None;
        self.played = None;
        self.welcome_message = None;
        self.tags = Arc::new(TagCache::new(TAG_CACHE_CAPACITY));
        self.tabs = Tabs::default();
        self.open_root(Page::Home);
        if let Some(loader) = self.loader.take() {
            loader.cancel();
        }
        self.scan_again = false;
        self.start_scan(true);
        self.start_watching();
    }

    /// Watches the music folder when the automatic scan is on (replacing an earlier watcher).
    fn start_watching(&mut self) {
        self.watcher = None;
        if !self.settings.auto_scan {
            return;
        }
        let Some(folder) = self.settings.music_folder.clone() else {
            return;
        };
        let repaint_ctx = self.ctx.clone();
        self.watcher = Some(FolderWatcher::start(
            &folder,
            &self.scan_timing,
            Arc::new(move || repaint_ctx.request_repaint()),
        ));
    }

    /// A scan asked for by the watcher: now, or after the one that is running.
    fn scan_requested(&mut self) {
        if self.loader.is_some() {
            self.scan_again = true;
        } else if self.settings.music_folder.is_some() && self.library.is_some() {
            self.start_scan(false);
        }
    }

    /// Scans the music folder again; unchanged files are not read again.
    pub fn rescan(&mut self) {
        if self.settings.music_folder.is_some() && self.loader.is_none() {
            self.start_scan(false);
        }
    }

    fn start_scan(&mut self, show_cached: bool) {
        let Some(folder) = self.settings.music_folder.clone() else {
            return;
        };
        let repaint_ctx = self.ctx.clone();
        self.progress = None;
        self.loader = Some(Loader::start(
            folder,
            self.paths.cache_file.clone(),
            Arc::clone(&self.tags),
            show_cached,
            Arc::new(move || repaint_ctx.request_repaint()),
        ));
    }

    fn set_library(&mut self, loaded: LoadedLibrary) {
        // A scan that found nothing new changes nothing on screen (not even the selection).
        let unchanged = self.library.as_ref().is_some_and(|current| {
            let current = &current.loaded;
            current.root == loaded.root
                && current.library.tracks.len() == loaded.library.tracks.len()
                && current.skipped.len() == loaded.skipped.len()
                && current
                    .library
                    .tracks
                    .iter()
                    .zip(&loaded.library.tracks)
                    .all(|(a, b)| a.path == b.path && a.modified == b.modified)
        });
        if unchanged {
            return;
        }
        let view = Arc::new(LibraryView::new(loaded));
        keep_known(&view, &mut self.page, &mut self.history);
        self.tabs
            .for_each_parked(|tab| keep_known(&view, &mut tab.page, &mut tab.history));
        self.library = Some(view);
        self.search_cache = None;
        self.sorted = None;
        self.played = None;
        self.selection = None;
    }

    /// Puts back the queue of the last run, once, when the first scan has finished (so that
    /// tracks deleted since are known to be gone).
    fn restore_queue(&mut self) {
        if self.queue_restored {
            return;
        }
        self.queue_restored = true;
        let (Some(saved), Some(library)) = (self.saved_queue.take(), self.library.clone()) else {
            return;
        };
        if !self.playback.queue().is_empty() {
            return;
        }
        // Music started while the folder was still being read keeps playing.
        if self.playback.current().is_some() {
            return;
        }
        let library = &library.loaded.library;
        if let Some(restored) = saved.resolve(|path| {
            let track = library.tracks.get(place_of(library, path)?)?;
            Some(Arc::clone(track))
        }) {
            self.playback.restore(
                restored.tracks,
                restored.order,
                restored.position,
                restored.elapsed,
            );
        }
    }

    /// Saves the queue when it changed and when playback was paused or stopped, and its position
    /// every few seconds while music plays; always the whole queue with `now`.
    fn save_queue(&mut self, now: bool) {
        if !self.queue_restored {
            return;
        }
        let due = self.save_schedule.due(
            self.playback.queue().revision(),
            self.playback.status(),
            Instant::now(),
        );
        let Some(save) = (if now { Some(Save::Queue) } else { due }) else {
            return;
        };
        let Some(path) = &self.paths.queue_file else {
            return;
        };
        let saved = match save {
            Save::Queue => SavedQueue::of(&self.playback).save(path),
            Save::Position => session::save_position(path, &self.playback),
        };
        if let Err(error) = saved {
            log::warn!("cannot save the queue to {}: {error}", path.display());
        }
    }

    fn handle_loader(&mut self) {
        let Some(loader) = &self.loader else {
            return;
        };
        for event in loader.poll() {
            match event {
                LoaderEvent::Cached(loaded) => {
                    if self.library.is_none() {
                        self.set_library(loaded);
                    }
                }
                // Not under the hands of someone who is picking tracks.
                LoaderEvent::Partial(loaded) => {
                    if self.selection.is_none() {
                        self.set_library(loaded);
                    }
                }
                LoaderEvent::Progress { done, total } => self.progress = Some((done, total)),
                LoaderEvent::Finished(loaded) => {
                    self.set_library(loaded);
                    self.restore_queue();
                    self.progress = None;
                    self.loader = None;
                    if std::mem::take(&mut self.scan_again) {
                        self.start_scan(false);
                    }
                    return;
                }
                LoaderEvent::Failed(message) => {
                    self.library = None;
                    self.progress = None;
                    self.loader = None;
                    self.watcher = None;
                    self.scan_again = false;
                    self.tabs = Tabs::default();
                    self.open_root(Page::Home);
                    self.welcome_message = Some(format!("{message} Choose it again."));
                    return;
                }
            }
        }
    }

    /// The search result for the current text, computed once per text.
    pub(crate) fn search_result(&mut self) -> Option<Arc<SearchResult>> {
        let library = self.library.as_ref()?;
        let query = views::clean_query(&self.search);
        if query.is_empty() {
            return None;
        }
        if let Some((cached, result)) = &self.search_cache
            && *cached == query
        {
            return Some(Arc::clone(result));
        }
        let result = Arc::new(library.loaded.library.search(&query));
        self.search_cache = Some((query, Arc::clone(&result)));
        Some(result)
    }

    /// What the home page shows of the play counts, computed once per play and library.
    pub(crate) fn played(&mut self, library: &LibraryView) -> Arc<Played> {
        let revision = self.plays.revision();
        if let Some((made_from, played)) = &self.played
            && *made_from == revision
        {
            return Arc::clone(played);
        }
        let played = Arc::new(Played::of(&self.plays, library));
        self.played = Some((revision, Arc::clone(&played)));
        played
    }

    /// The tracks table order, computed once per sort and library.
    pub(crate) fn sorted_tracks(&mut self) -> Arc<Vec<usize>> {
        if let Some((sort, order)) = &self.sorted
            && *sort == self.track_sort
        {
            return Arc::clone(order);
        }
        let order = Arc::new(
            self.library
                .as_ref()
                .map(|library| views::sorted_indices(library.tracks(), self.track_sort))
                .unwrap_or_default(),
        );
        self.sorted = Some((self.track_sort, Arc::clone(&order)));
        order
    }

    /// The tracks of a list, in the order shown.
    pub(crate) fn list_tracks(&mut self, list: &ListId) -> Vec<Arc<Track>> {
        let Some(library) = self.library.clone() else {
            return Vec::new();
        };
        match list {
            ListId::AllTracks => self
                .sorted_tracks()
                .iter()
                .filter_map(|&index| library.tracks().get(index).cloned())
                .collect(),
            ListId::RecentTracks => library.recent_tracks().cloned().collect(),
            ListId::MostPlayed => self
                .played(&library)
                .tracks
                .iter()
                .filter_map(|&index| library.tracks().get(index).cloned())
                .collect(),
            ListId::Album(id) => library
                .album(id)
                .map(|album| album.tracks.clone())
                .unwrap_or_default(),
            ListId::Artist(id) => library
                .artist(id)
                .map(|artist| {
                    artist
                        .albums
                        .iter()
                        .flat_map(|album| album.tracks.iter().cloned())
                        .chain(artist.loose_tracks.iter().cloned())
                        .collect()
                })
                .unwrap_or_default(),
            ListId::ArtistLoose(id) => library
                .artist(id)
                .map(|artist| artist.loose_tracks.clone())
                .unwrap_or_default(),
            ListId::Search => self
                .search_result()
                .map(|result| result.tracks.clone())
                .unwrap_or_default(),
        }
    }

    /// Plays the track at `index` of `list` and queues the rest of the list.
    pub fn play_from(&mut self, list: &ListId, index: usize) {
        let tracks = self.list_tracks(list);
        if tracks.is_empty() {
            return;
        }
        self.playback.play_list(tracks, index);
        self.selection = Some((list.clone(), index));
    }

    /// Switches shuffle on and plays `list` from a random track.
    pub fn play_shuffled(&mut self, list: &ListId) {
        let tracks = self.list_tracks(list);
        if tracks.is_empty() {
            return;
        }
        if !self.playback.shuffle() {
            self.toggle_shuffle();
        }
        let start = Rng::from_time().below(tracks.len());
        self.playback.play_list(tracks, start);
        self.selection = Some((list.clone(), start));
    }

    /// Queues `track` to play after the current one (or plays it when nothing is queued).
    pub fn play_next(&mut self, track: Arc<Track>) {
        let title = track.title.clone();
        let queued = !self.playback.queue().is_empty();
        self.playback.play_next(track);
        if queued {
            self.notify(format!("“{title}” will play next."));
        }
    }

    /// Queues `track` after everything else (or plays it when nothing is queued).
    pub fn add_to_queue(&mut self, track: Arc<Track>) {
        let title = track.title.clone();
        let queued = !self.playback.queue().is_empty();
        self.playback.add_to_queue(track);
        if queued {
            self.notify(format!("“{title}” was added to the queue."));
        }
    }

    pub(crate) fn select(&mut self, list: &ListId, index: usize) {
        self.selection = Some((list.clone(), index));
    }

    pub(crate) fn is_selected(&self, list: &ListId, index: usize) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|(selected, at)| selected == list && *at == index)
    }

    // ----- Frame -----

    /// Everything that must go on while the window is not shown (minimised or hidden), when
    /// eframe calls [`eframe::App::logic`] without drawing: the scan's results and the watcher's
    /// requests, the system's media commands, playback (the next track when one ends), the
    /// update check and its result, what the system's media panel shows, and saving the queue. It reads no input and no input time
    /// (while the window is hidden, both are those of the last frame shown).
    pub fn tick(&mut self, ctx: &egui::Context) {
        self.flacora.poll(ctx);
        self.flacora
            .sync_music_folder(self.settings.music_folder.as_deref());
        if std::mem::take(&mut self.flacora.music_changed)
            && self.flacora.app.settings.use_music_folder
        {
            self.scan_requested();
        }
        self.handle_loader();
        if self
            .watcher
            .as_ref()
            .is_some_and(FolderWatcher::take_request)
        {
            self.scan_requested();
        }
        let commands = self
            .media
            .as_mut()
            .map(|media| media.poll())
            .unwrap_or_default();
        for command in commands {
            if !media::apply(&command, &mut self.playback) {
                match command {
                    MediaCommand::Raise => {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    MediaCommand::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                    _ => {}
                }
            }
        }
        self.playback.tick();
        self.count_play();
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            let in_flacora = matches!(self.page, Page::Flacora);
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .filter(|path| {
                    in_flacora
                        || path.extension().is_some_and(|extension| {
                            flacora::store::PACKAGE_EXTENSIONS
                                .iter()
                                .any(|accepted| extension.eq_ignore_ascii_case(accepted))
                        })
                })
                .collect()
        });
        if !dropped.is_empty() {
            self.flacora.app.install_files(&dropped);
        }
        // Shown (with the time they appear) on the next frame drawn.
        self.pending_notices.extend(self.playback.take_notices());
        self.update_discord(ctx);
        let repaint = self.repaint();
        if let Some(wait) = self
            .updates
            .tick(Instant::now(), self.settings.auto_update, &repaint)
        {
            ctx.request_repaint_after(wait);
        }
        if self.playback.is_playing() {
            ctx.request_repaint_after(if self.seek_line_active {
                SEEKING_REPAINT
            } else if ctx.input(|input| input.viewport().focused == Some(false)) {
                BACKGROUND_REPAINT
            } else {
                PLAYING_REPAINT
            });
        }
        self.publish_and_save();
    }

    /// Counts the playing track as played once it has been heard for long enough.
    fn count_play(&mut self) {
        let heard = self.playback.current().map(|track| Heard {
            path: &track.path,
            slot: self.playback.queue().position(),
            position: self.playback.position(),
            length: self.playback.duration(),
            playing: self.playback.is_playing(),
        });
        let path = heard.map(|heard| heard.path.to_owned());
        if self.listening.tick(heard, Instant::now())
            && let Some(path) = path
        {
            self.plays.record(&path, unix_seconds());
            self.plays.save();
        }
    }

    /// Gives back the memory that only drawing needs once the window has been `hidden` for a
    /// while; the next frame drawn makes it again.
    fn rest_while_hidden(&mut self, ctx: &egui::Context, hidden: bool, now: Instant) {
        if !hidden {
            self.hidden_since = None;
            self.resting = false;
            return;
        }
        let since = *self.hidden_since.get_or_insert(now);
        if self.resting {
            return;
        }
        let left = RESTS_AFTER.saturating_sub(now.saturating_duration_since(since));
        if left.is_zero() {
            self.resting = true;
            self.covers.release();
            glass::release(ctx);
        } else {
            ctx.request_repaint_after(left);
        }
    }

    /// Tells Discord what plays, when it changed (a new track, a pause, a seek, the cover's
    /// address arriving): the Discord thread paces and sends it.
    fn update_discord(&mut self, ctx: &egui::Context) {
        let now = unix_seconds();
        for (key, answer) in self.covers.take_addresses() {
            self.discord_covers
                .record(&key, answer, now, Instant::now());
        }
        let playing = if self.settings.discord_presence {
            self.discord_activity_now(now)
        } else {
            None
        };
        // Questions about covers of tracks no longer playing are dropped before they are asked.
        let cover_key = playing
            .as_ref()
            .and_then(|playing| playing.cover_key.clone());
        if cover_key != self.discord_cover_key {
            for dropped in self.covers.drop_addresses_except(cover_key.as_deref()) {
                self.discord_covers.forget(&dropped);
            }
            self.discord_cover_key = cover_key;
        }
        let wanted = match playing {
            None => {
                self.discord_hold.clear();
                None
            }
            Some(playing) => {
                // The first activity of a track waits a moment for its cover.
                let looking_up = playing
                    .cover_key
                    .as_deref()
                    .is_some_and(|key| self.discord_covers.is_waiting(key));
                if !self
                    .discord_hold
                    .allows(&playing.track, looking_up, Instant::now())
                {
                    if let Some(wait) = self.discord_hold.remaining(Instant::now()) {
                        ctx.request_repaint_after(wait);
                    }
                    return;
                }
                Some(playing.activity)
            }
        };
        let changed = match &self.discord_asked {
            None => true,
            Some(Some(asked)) => wanted.as_ref().is_none_or(|wanted| !wanted.same_as(asked)),
            Some(None) => wanted.is_some(),
        };
        if changed {
            if let Some(discord) = &self.discord {
                discord.want(wanted.clone());
            }
            self.discord_asked = Some(wanted);
        }
    }

    /// The activity for the track playing now (`None` when nothing plays), at `now` (Unix time
    /// in seconds). The address of its album's cover is asked for once (per album, or per
    /// track without an album) when covers may be looked up online; until it is known, the
    /// logo is shown.
    fn discord_activity_now(&mut self, now: u64) -> Option<PlayingForDiscord> {
        if !self.playback.is_playing() {
            return None;
        }
        let track = self.playback.current()?.clone();
        let position = self.playback.position().as_secs_f64();
        let now_exact = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(now as f64, |since| since.as_secs_f64());
        let start = (now_exact - position).round() as i64;
        let end = self
            .playback
            .duration()
            .filter(|duration| !duration.is_zero())
            .map(|duration| start + duration.as_secs_f64().round() as i64);
        let artist = track
            .artist
            .as_ref()
            .or(track.album_artist.as_ref())
            .map(ToString::to_string);
        let album = track
            .album
            .as_ref()
            .map(ToString::to_string)
            .filter(|album| !album.trim().is_empty());
        let album_artist = track
            .album_artist
            .as_ref()
            .or(track.artist.as_ref())
            .map(ToString::to_string)
            .unwrap_or_default();
        let cover_key = match (&album, &artist) {
            (Some(album), _) if !album_artist.trim().is_empty() => {
                Some(discord_covers::key(&album_artist, album))
            }
            (None, Some(artist)) => Some(discord_covers::track_key(artist, &track.title)),
            _ => None,
        };
        let mut image = LOGO_URL.to_owned();
        if let Some(key) = &cover_key {
            match self.discord_covers.get(key, now) {
                Known::Address(address) => image = address,
                Known::None => {}
                Known::Unknown => {
                    if self.settings.online
                        && self.online_allowed
                        && self.discord_covers.should_ask(key, Instant::now())
                    {
                        self.covers.find_address(
                            key,
                            AddressQuery {
                                album_artist,
                                album,
                                artist: artist.clone().unwrap_or_default(),
                                title: track.title.to_string(),
                            },
                        );
                    }
                }
            }
        }
        Some(PlayingForDiscord {
            track: track.id.to_string(),
            cover_key,
            activity: Activity {
                title: track.title.to_string(),
                artist,
                start: Some(start),
                end,
                image,
            },
        })
    }

    /// Tells the system what plays and saves the queue when needed (both only act on changes,
    /// or every few seconds for the queue while music plays).
    fn publish_and_save(&mut self) {
        if let Some(media) = &mut self.media {
            let now = NowPlaying::of(&self.playback);
            media.publish(now.as_ref());
        }
        self.save_queue(false);
    }

    /// The drawing part's work before drawing: covers, notices, keyboard shortcuts.
    fn before_frame(&mut self, ctx: &egui::Context) {
        self.covers.poll(ctx);
        for text in std::mem::take(&mut self.pending_notices) {
            self.notify(text);
        }
        let now = ctx.input(|i| i.time);
        self.notices
            .retain(|notice| now - notice.since < NOTICE_SECONDS);
        if !self.notices.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        self.enter_pressed = false;
        // A modal window keeps the keys (Escape closes it).
        if self.picker.is_some() || self.show_licences {
            return;
        }
        let typing = ctx.text_edit_focused();
        let has_selection = self.selection.is_some();
        // An open menu keeps Escape (to close it) and Enter for itself; the mouse's back button
        // does nothing while one is open either.
        let menu_open = Popup::is_any_open(ctx);
        let tab_keys = Modifiers::CTRL | Modifiers::SHIFT;
        let (new_tab, close_tab, previous_tab, next_tab) = ctx.input_mut(|input| {
            (
                input.consume_key(Modifiers::COMMAND, Key::T),
                input.consume_key(Modifiers::COMMAND, Key::W),
                input.consume_key(tab_keys, Key::Tab),
                input.consume_key(Modifiers::CTRL, Key::Tab),
            )
        });
        if new_tab {
            self.open_tab(Page::Home, true);
        }
        if close_tab {
            self.close_tab(self.tabs.active());
        }
        if previous_tab {
            self.select_tab(self.tabs.neighbour(-1));
        }
        if next_tab {
            self.select_tab(self.tabs.neighbour(1));
        }
        let (space, find, enter, escape, mouse_back) = ctx.input_mut(|input| {
            (
                !typing && input.consume_key(Modifiers::NONE, Key::Space),
                input.consume_key(Modifiers::COMMAND, Key::F),
                !typing
                    && !menu_open
                    && has_selection
                    && input.consume_key(Modifiers::NONE, Key::Enter),
                !typing && !menu_open && input.consume_key(Modifiers::NONE, Key::Escape),
                !menu_open && input.pointer.button_pressed(PointerButton::Extra1),
            )
        });
        if space {
            self.playback.toggle();
        }
        if find && self.library.is_some() {
            self.open_search();
        }
        if escape || mouse_back {
            self.back();
        }
        self.enter_pressed = enter;
    }

    /// Plays the selected track when Enter was pressed; passes on what the clicks of this frame
    /// changed (to the system's media panel and the saved queue) without waiting for the next
    /// tick.
    fn after_frame(&mut self) {
        if self.enter_pressed
            && let Some((list, index)) = self.selection.clone()
        {
            self.play_from(&list, index);
        }
        self.enter_pressed = false;
        self.publish_and_save();
    }

    /// Runs [`Self::tick`] and draws one frame of the application into `ui` (the whole window).
    /// For callers that drive the application themselves (the self-test); eframe calls the two
    /// parts separately (see the `eframe::App` implementation).
    pub fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.tick(&ctx);
        self.paint(ui);
    }

    /// Draws one frame of the application into `ui` (the whole window), without the tick.
    fn paint(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let window = ui.max_rect();
        self.window_rect = Some(window);
        if self.settling > 0 {
            self.settling -= 1;
            ctx.request_repaint();
        }
        self.before_frame(&ctx);

        self.sidebar_rect = None;
        self.queue_rect = None;
        self.page_area = None;
        self.page_scroll_rect = None;
        self.search_field_geometry = None;
        self.detail_picture = None;
        let in_flacora = matches!(self.page, Page::Flacora);
        self.flacora.set_visible(in_flacora);
        let palette = theme::Palette::of(self.settings.theme);
        let tint = self.backdrop_tint(&ctx, &palette);
        widgets::paint_backdrop(ui.painter(), window, tint, &palette);
        if self.library.is_none() && self.loader.is_none() && !in_flacora {
            self.welcome(ui);
            self.title_bar(&ctx, window, None, egui::Order::Middle);
        } else {
            self.sidebar(ui, tint);
            let queue = ctx.animate_bool_with_time_and_easing(
                Id::unique("queue-shown"),
                self.show_queue,
                QUEUE_SECONDS,
                egui::emath::easing::cubic_out,
            );
            if queue > 0.0 {
                self.queue_panel(ui, tint, queue);
            } else {
                self.queue_drag = None;
            }
            let area = self.main_area(ui);
            self.player_pill(&ctx, area);
            self.title_bar(&ctx, window, Some((area, tint)), egui::Order::Middle);
        }
        if self.dialog_open() {
            self.title_bar(&ctx, window, None, egui::Order::Tooltip);
        }

        if let Some(picker) = &mut self.picker {
            match picker.show(&ctx) {
                PickerOutcome::Open => {}
                PickerOutcome::Cancelled => self.picker = None,
                PickerOutcome::Chosen(folder) => {
                    self.picker = None;
                    self.set_music_folder(folder);
                }
            }
        }
        self.skipped_window(&ctx);
        self.licences_window(&ctx, window);
        self.notices_overlay(&ctx);
        if !cfg!(target_os = "macos") {
            // Over everything else, so that an edge can always be taken hold of.
            let layer = egui::LayerId::new(egui::Order::Foreground, Id::unique("window-edges"));
            let builder = egui::UiBuilder::new().layer_id(layer).max_rect(window);
            let mut edges = egui::Ui::new(ctx.clone(), Id::unique("window-edges"), builder);
            titlebar::resize_edges(&mut edges, window);
        }
        self.after_frame();
    }

    /// The colour of the light behind the page: that of the album shown, or else of the music
    /// playing.
    fn backdrop_tint(&mut self, ctx: &egui::Context, palette: &theme::Palette) -> egui::Color32 {
        let shown = match &self.page {
            Page::Album(id) => self.covers.colour(id),
            _ => None,
        };
        let playing = || {
            let track = self.playback.current()?;
            let album = self.library.as_deref().and_then(|l| l.album_of(track));
            match album {
                Some(album) => self.covers.colour(&album.id),
                None => self.covers.colour(&track_cover_key(track)),
            }
        };
        match shown.or_else(playing) {
            Some(colour) => self.tint = colour,
            // A cover on its way keeps the light as it is.
            None if self.covers.pending() == 0 => self.tint = palette.glow,
            None => {}
        }
        let [r, g, b, _] = self.tint.to_array();
        let ease = |name: &str, channel: u8| {
            let id = Id::unique(("backdrop", name));
            ctx.animate_value_with_time(id, f32::from(channel), TINT_SECONDS) as u8
        };
        egui::Color32::from_rgb(ease("r", r), ease("g", g), ease("b", b))
    }

    /// Whether a dialog is open, which keeps everything under it from being clicked.
    fn dialog_open(&self) -> bool {
        self.picker.is_some() || self.show_licences || self.show_skipped
    }

    /// The bar at the top of the window, over the page that scrolls under it. `page` is where
    /// the page is and the light behind it; without one (the welcome screen, and over a dialog,
    /// so that the window can still be moved and closed), only the buttons of the window are
    /// there.
    fn title_bar(
        &mut self,
        ctx: &egui::Context,
        window: egui::Rect,
        page: Option<(egui::Rect, egui::Color32)>,
        order: egui::Order,
    ) {
        let labels: Vec<(String, Icon)> = if page.is_some() {
            self.tabs
                .pages(&self.page)
                .map(|page| self.tab_label(page))
                .collect()
        } else {
            Vec::new()
        };
        let tabs: Vec<TabLabel<'_>> = labels
            .iter()
            .map(|(title, icon)| TabLabel { title, icon: *icon })
            .collect();
        let maximised = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
        let bar = TitleBar {
            tabs: &tabs,
            active: self.tabs.active(),
            can_go_back: !self.history.is_empty(),
            can_add_tab: self.tabs.can_open(),
            maximised,
            window_buttons: !cfg!(target_os = "macos")
                && (order != egui::Order::Middle || !self.dialog_open()),
        };
        let left = page.map_or(window.left(), |(area, _)| area.left());
        let rect = egui::Rect::from_min_max(
            egui::pos2(left, window.top()),
            egui::pos2(window.right(), window.top() + titlebar::HEIGHT),
        );
        let palette = theme::Palette::of(self.settings.theme);
        let actions = egui::Area::new(Id::unique(("title-bar", order)))
            .order(order)
            .fixed_pos(rect.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.allocate_exact_size(rect.size(), egui::Sense::hover());
                if let Some((area, tint)) = page {
                    let across = area.x_range();
                    let height = crate::layout::PAGE_TOP;
                    let painter = ui.painter();
                    widgets::paint_top_fade(painter, window, across, height, tint, &palette);
                }
                titlebar::show(ui, rect, &bar)
            })
            .inner;
        for action in actions {
            match action {
                Action::Back => self.back(),
                Action::Select(index) => self.select_tab(index),
                Action::Close(index) => self.close_tab(index),
                Action::NewTab => self.open_tab(Page::Home, true),
                Action::Minimise => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                Action::ToggleMaximise => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximised));
                }
                Action::CloseWindow => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Action::DragWindow => ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag),
            }
        }
    }

    /// What a tab showing `page` is called, and its picture.
    fn tab_label(&self, page: &Page) -> (String, Icon) {
        let library = self.library.as_deref();
        let name = match page {
            Page::Album(id) => library
                .and_then(|library| library.album(id))
                .map(|album| album.name.clone()),
            Page::Artist(id) => library
                .and_then(|library| library.artist(id))
                .map(|artist| artist.name.clone()),
            _ => None,
        };
        let icon = match page {
            Page::Home => Icon::Home,
            Page::RecentlyAdded => Icon::Recent,
            Page::Albums | Page::Album(_) => Icon::Albums,
            Page::Artists | Page::Artist(_) => Icon::Artists,
            Page::Tracks => Icon::Tracks,
            Page::Flacora => Icon::Flacora,
            Page::Settings => Icon::Settings,
            Page::Search => Icon::Search,
        };
        let title = name.unwrap_or_else(|| crate::pages::page_title(page).to_owned());
        (title, icon)
    }

    /// Stops playback and background work (the window is closing).
    pub fn shutdown(&mut self) {
        // The queue first, while the position in the current track is still known.
        self.save_queue(true);
        self.playback.shutdown();
        if let Some(loader) = self.loader.take() {
            loader.cancel();
        }
        self.watcher = None;
        self.save_settings();
        self.plays.save();
        // Discord: the activity is cleared and the connection closed (a moment at most).
        if let Some(discord) = &mut self.discord {
            discord.shutdown();
        }
    }
}

impl eframe::App for PlayerApp {
    /// Called before every [`Self::ui`], and alone while the window is minimised or hidden
    /// (when something asked for a repaint: the end of a track, a media key, a scan, or the
    /// timer while music plays).
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let window = frame.winit_window();
        let hidden = window.is_some_and(|window| window.is_minimized() == Some(true));
        self.rest_while_hidden(ctx, hidden, Instant::now());
        self.tick(ctx);
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        let side = input.max_texture_side.unwrap_or(TEXT_TEXTURE_SIDE);
        input.max_texture_side = Some(side.min(TEXT_TEXTURE_SIDE));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.paint(ui);
    }

    fn on_exit(&mut self) {
        self.shutdown();
    }

    /// eframe keeps only the window's size and position (in `window.ron`), not the state of
    /// the interface.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        crate::theme::Palette::of(self.settings.theme)
            .background
            .to_normalized_gamma_f32()
    }
}

/// Seconds since 1970.
fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Sends a `page` about an album or artist that is gone from the library back to its list, and
/// takes the pages like it out of `history`.
fn keep_known(library: &LibraryView, page: &mut Page, history: &mut Vec<Page>) {
    let replacement = match page {
        Page::Album(id) if library.album(id).is_none() => Some(Page::Albums),
        Page::Artist(id) if library.artist(id).is_none() => Some(Page::Artists),
        _ => None,
    };
    history.retain(|page| match page {
        Page::Album(id) => library.album(id).is_some(),
        Page::Artist(id) => library.artist(id).is_some(),
        _ => true,
    });
    if let Some(list) = replacement {
        if history.last() == Some(&list) {
            history.pop();
        }
        *page = list;
    }
    history.dedup();
}

/// The icon as a texture, for the welcome screen and the sidebar.
fn load_icon(ctx: &egui::Context) -> Option<TextureHandle> {
    let image = image::load_from_memory(ICON_PNG)
        .inspect_err(|error| log::warn!("cannot decode the icon: {error}"))
        .ok()?
        .to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    Some(ctx.load_texture("icon", image, egui::TextureOptions::LINEAR))
}

/// The icon in the form the window wants.
pub fn window_icon() -> Option<egui::IconData> {
    eframe::icon_data::from_png_bytes(ICON_PNG)
        .inspect_err(|error| log::warn!("cannot decode the window icon: {error}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustmusic_core::library::{TagCache, scan};

    fn fixture_view() -> (tempfile::TempDir, LoadedLibrary) {
        let dir = tempfile::tempdir().unwrap();
        crate::fixture::write_library(dir.path(), false).unwrap();
        let files = scan(dir.path(), &TagCache::new(1000)).unwrap();
        let loaded = LoadedLibrary::from_files(dir.path().to_path_buf(), &files);
        (dir, loaded)
    }

    #[test]
    fn recently_added_follows_the_file_times() {
        let (_dir, loaded) = fixture_view();
        let view = LibraryView::new(loaded);
        let albums: Vec<&str> = view
            .recent_albums()
            .take(4)
            .map(|album| album.name.as_str())
            .collect();
        assert_eq!(albums, crate::fixture::RECENTLY_ADDED);
        assert_eq!(
            view.recent_albums().count(),
            view.loaded.library.albums.len()
        );

        let tracks: Vec<&str> = view
            .recent_tracks()
            .take(5)
            .map(|track| track.title.as_str())
            .collect();
        assert_eq!(
            tracks,
            [
                "Neon Rain",
                "Slow Dance",
                "Taxi Lights",
                "Last Call",
                "夜明けの街"
            ]
        );
        assert_eq!(view.recent_tracks().count(), view.tracks().len());

        let (artist, album) = view.recent_artists().next().unwrap();
        assert_eq!(artist.name, "The Velvet Hours");
        assert_eq!(album.name, "Midnight Avenue");
        assert_eq!(
            view.artist_picture(&artist.id)
                .map(|album| album.name.as_str()),
            Some("Midnight Avenue")
        );
        let neon_rain = view.recent_tracks().next().unwrap();
        assert_eq!(
            view.album_of(neon_rain).map(|album| album.name.as_str()),
            Some("Midnight Avenue")
        );
        let loose = view
            .tracks()
            .iter()
            .find(|track| track.title == "Voice Memo")
            .unwrap();
        assert!(view.album_of(loose).is_none());
    }

    #[test]
    fn without_file_times_the_library_order_is_kept() {
        let (_dir, mut loaded) = fixture_view();
        let mut tracks: Vec<Track> = loaded
            .library
            .tracks
            .iter()
            .map(|track| Track::clone(track))
            .collect();
        for track in &mut tracks {
            track.modified = None;
        }
        loaded.library = rustmusic_core::grouping::build(tracks);
        let view = LibraryView::new(loaded);
        let recent: Vec<&str> = view
            .recent_albums()
            .map(|album| album.id.as_str())
            .collect();
        let listed: Vec<&str> = view
            .loaded
            .library
            .albums
            .iter()
            .map(|album| album.id.as_str())
            .collect();
        assert_eq!(recent, listed);
    }
}
