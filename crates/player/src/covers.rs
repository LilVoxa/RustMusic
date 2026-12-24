//! Cover images, loaded lazily off the window's thread and kept as textures in a bounded cache.
//!
//! The sources are the server's: the picture embedded in the file, then an image file next to
//! it, then (when online extras are on) the Cover Art Archive, found through MusicBrainz. Only
//! bytes that are recognisably JPEG, PNG, GIF, WebP or BMP are decoded and shown. Requests are
//! served newest first, so the covers on screen come before those scrolled past.
//!
//! Covers come in two sizes: small ones for rows, the queue and the player, large ones for
//! cards and the album page. The textures are bounded by their bytes, least recently used
//! first.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions, load::SizedTexture};
use rustmusic_core::config::{DEFAULT_COVERART_URL, DEFAULT_MUSICBRAINZ_URL, parse_base_url};
use rustmusic_core::covers::{embedded_cover, folder_cover, sniff_image_type};
use rustmusic_core::online::{CoverAddress, CoverQuery, OnlineClient};

use crate::audio::Repaint;
use crate::cover_store::{CoverStore, Stored};

/// Side of the large square textures, in pixels.
pub const COVER_PIXELS: u32 = 320;
/// Side of the small square textures, in pixels: sharp up to 56 points at 2x.
pub const SMALL_COVER_PIXELS: u32 = 128;
/// Most texture bytes kept at once (4 bytes per pixel): about 60 large or 380 small covers.
pub const MAX_TEXTURE_BYTES: usize = 24 * 1024 * 1024;
/// Largest image file read from a music folder.
const MAX_FILE_BYTES: u64 = 30 * 1024 * 1024;
/// Images with more pixels than this are decoded one at a time: decoding one takes many
/// megabytes for a moment (a 3000x3000 cover takes 36 MB).
const BIG_IMAGE_PIXELS: u64 = 1000 * 1000;
/// Threads looking for local covers.
const LOCAL_WORKERS: usize = 2;
/// Downloaded covers kept in memory by the online client: none, they are kept on disk.
const ONLINE_IMAGE_CACHE_BYTES: u64 = 0;

/// Held while a big image is decoded, by whichever thread decodes it.
static BIG_DECODE: Mutex<()> = Mutex::new(());

/// The size a cover is shown at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoverSize {
    /// At most 56 points: rows, the queue, the player.
    Small,
    /// Cards and the album page.
    Large,
}

impl CoverSize {
    /// Side of the square texture, in pixels.
    pub fn pixels(self) -> u32 {
        match self {
            Self::Small => SMALL_COVER_PIXELS,
            Self::Large => COVER_PIXELS,
        }
    }
}

/// What is needed to find a cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverRequest {
    /// Identifies the cover in the cache (an album or track id).
    pub key: String,
    /// The audio file whose cover is wanted.
    pub file: PathBuf,
    /// Album artist (or artist) and album name, for the online lookup.
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// A request with the size it is wanted at (the size is kept apart so that the callers
/// building requests need not know it).
#[derive(Debug, Clone, PartialEq, Eq)]
struct CoverJob {
    request: CoverRequest,
    size: CoverSize,
}

/// The state of one cover.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cover {
    Ready(SizedTexture),
    Loading,
    Missing,
}

enum Slot {
    Loading,
    Ready {
        texture: TextureHandle,
        /// The frame it was last drawn in (see [`CoverCache::clock`]).
        used: u64,
        /// Bytes of the texture.
        bytes: usize,
        /// A deep version of the cover's main colour, for backgrounds.
        colour: Color32,
    },
    Missing,
    /// The online services could not be asked: looked for again from `at`.
    Retry {
        at: Instant,
    },
}

/// The two sizes of one cover.
#[derive(Default)]
struct Entry {
    small: Option<Slot>,
    large: Option<Slot>,
}

impl Entry {
    fn slot(&self, size: CoverSize) -> Option<&Slot> {
        match size {
            CoverSize::Small => self.small.as_ref(),
            CoverSize::Large => self.large.as_ref(),
        }
    }

    fn slot_mut(&mut self, size: CoverSize) -> &mut Option<Slot> {
        match size {
            CoverSize::Small => &mut self.small,
            CoverSize::Large => &mut self.large,
        }
    }

    fn slots(&self) -> impl Iterator<Item = &Slot> {
        self.small.iter().chain(self.large.iter())
    }

    fn is_empty(&self) -> bool {
        self.small.is_none() && self.large.is_none()
    }
}

/// A slot's answer to the window, marking it used in frame `clock`.
fn shown(slot: &mut Slot, clock: u64) -> Cover {
    match slot {
        Slot::Ready { texture, used, .. } => {
            *used = clock;
            Cover::Ready(SizedTexture::from_handle(texture))
        }
        Slot::Loading => Cover::Loading,
        Slot::Missing | Slot::Retry { .. } => Cover::Missing,
    }
}

/// A stack of requests shared by worker threads; the newest request is served first, except
/// that the requests marked as urgent are served before all others.
struct Jobs<T> {
    pending: Mutex<Vec<T>>,
    wake: Condvar,
    closed: AtomicBool,
    urgent: fn(&T) -> bool,
}

impl<T> Jobs<T> {
    fn new() -> Arc<Self> {
        Self::with_urgent(|_| false)
    }

    /// A stack whose requests for which `urgent` says yes go first (the newest of them first).
    fn with_urgent(urgent: fn(&T) -> bool) -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            closed: AtomicBool::new(false),
            urgent,
        })
    }

    fn push(&self, request: T) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        self.wake.notify_one();
    }

    /// The newest urgent request, or else the newest request, waiting for one; `None` once
    /// closed.
    fn pop(&self) -> Option<T> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if self.closed.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(index) = pending.iter().rposition(self.urgent) {
                return Some(pending.remove(index));
            }
            if let Some(request) = pending.pop() {
                return Some(request);
            }
            pending = self
                .wake
                .wait(pending)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Takes out the waiting requests for which `drop` says yes.
    fn remove(&self, mut drop: impl FnMut(&T) -> bool) -> Vec<T> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let mut removed = Vec::new();
        let mut kept = Vec::new();
        for request in pending.drain(..) {
            if drop(&request) {
                removed.push(request);
            } else {
                kept.push(request);
            }
        }
        *pending = kept;
        removed
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }
}

/// What a lookup found.
enum Answer {
    Image(Decoded),
    NotFound,
    /// The online services could not be reached: worth asking again later.
    Unreachable,
}

type Found = (String, CoverSize, Answer);

/// The answer about a cover's web address: the key, and the address with how it was found
/// (`Ok(None)`: none was found) or `Err` when the services could not be asked.
pub type AddressFound = (String, Result<Option<CoverAddress>, ()>);

/// What a cover's web address is looked up for (for Discord): a track, with its album when
/// tagged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressQuery {
    pub album_artist: String,
    pub album: Option<String>,
    pub artist: String,
    pub title: String,
}

/// A job of the online thread.
enum OnlineJob {
    /// Find and download a cover.
    Picture(CoverJob),
    /// Find the web address of a track's album cover, without downloading it.
    Address { key: String, query: AddressQuery },
}

impl OnlineJob {
    /// The address question of the playing track goes before any picture: a picture can take
    /// many seconds, and Discord waits for the address.
    fn is_address(&self) -> bool {
        matches!(self, Self::Address { .. })
    }
}

/// The cover cache of the window.
pub struct CoverCache {
    entries: HashMap<String, Entry>,
    /// Counts frames (one per [`Self::poll`]); a texture drawn in the current frame is never
    /// dropped.
    clock: u64,
    local: Arc<Jobs<CoverJob>>,
    online_jobs: Arc<Jobs<OnlineJob>>,
    results: Receiver<Found>,
    /// The answers about covers' web addresses (for Discord).
    addresses: Receiver<AddressFound>,
    online: Arc<AtomicBool>,
    /// Set by [`Self::release`] (a minimised window): no texture is made until the next
    /// [`Self::poll`] or lookup.
    released: bool,
    /// How long a cover whose services could not be reached waits before it is asked again.
    retry_delay: Duration,
}

/// Wait before asking the online services again after they could not be reached.
const RETRY_DELAY: Duration = Duration::from_secs(60);

impl CoverCache {
    /// Starts the worker threads. `online` says whether the Cover Art Archive may be asked.
    /// `store` keeps the covers found online on disk (`None`: nothing is written).
    pub fn new(online: bool, repaint: Repaint, store: Option<CoverStore>) -> Self {
        let (sender, results) = mpsc::channel();
        let (address_sender, addresses) = mpsc::channel();
        let local = Jobs::new();
        let online_jobs = Jobs::with_urgent(OnlineJob::is_address);
        let online_flag = Arc::new(AtomicBool::new(online));
        for index in 0..LOCAL_WORKERS {
            let worker = LocalWorker {
                jobs: Arc::clone(&local),
                online_jobs: Arc::clone(&online_jobs),
                online: Arc::clone(&online_flag),
                sender: sender.clone(),
                repaint: Arc::clone(&repaint),
            };
            let spawned = std::thread::Builder::new()
                .name(format!("rustmusic-covers-{index}"))
                .spawn(move || worker.run());
            if let Err(error) = spawned {
                log::error!("cannot start a cover thread: {error}");
            }
        }
        let worker = OnlineWorker {
            jobs: Arc::clone(&online_jobs),
            online: Arc::clone(&online_flag),
            store,
            sender,
            address_sender,
            repaint,
        };
        let spawned = std::thread::Builder::new()
            .name("rustmusic-online-covers".to_owned())
            .spawn(move || worker.run());
        if let Err(error) = spawned {
            log::error!("cannot start the online cover thread: {error}");
        }
        Self {
            entries: HashMap::new(),
            clock: 0,
            local,
            online_jobs,
            results,
            addresses,
            online: online_flag,
            released: false,
            retry_delay: RETRY_DELAY,
        }
    }

    /// Turns the online lookups on or off. Turning them on retries the covers not found.
    pub fn set_online(&mut self, online: bool) {
        self.online.store(online, Ordering::Relaxed);
        if online {
            for entry in self.entries.values_mut() {
                for size in [CoverSize::Small, CoverSize::Large] {
                    let slot = entry.slot_mut(size);
                    if matches!(slot, Some(Slot::Missing | Slot::Retry { .. })) {
                        *slot = None;
                    }
                }
            }
            self.entries.retain(|_, entry| !entry.is_empty());
        }
    }

    /// The large cover for `key` (cards, the album page); when it is not known yet, `request`
    /// is called and the cover is looked for in the background.
    pub fn get(&mut self, key: &str, request: impl FnOnce() -> CoverRequest) -> Cover {
        self.get_sized(key, CoverSize::Large, request)
    }

    /// The small cover for `key` (rows, the queue, the player: at most 56 points). A large
    /// one already loaded is used instead.
    pub fn get_small(&mut self, key: &str, request: impl FnOnce() -> CoverRequest) -> Cover {
        self.get_sized(key, CoverSize::Small, request)
    }

    /// The cover for `key` at `size`, looked for in the background when not known yet.
    pub fn get_sized(
        &mut self,
        key: &str,
        size: CoverSize,
        request: impl FnOnce() -> CoverRequest,
    ) -> Cover {
        let clock = self.clock;
        // The window is shown again: what was released comes back by being asked for.
        self.released = false;
        let entry = self.entries.entry(key.to_owned()).or_default();
        if size == CoverSize::Small
            && let Some(large @ Slot::Ready { .. }) = &mut entry.large
        {
            return shown(large, clock);
        }
        // Checked only when drawn, so waiting asks for no repaint.
        if let Some(Slot::Retry { at }) = entry.slot(size)
            && Instant::now() >= *at
        {
            *entry.slot_mut(size) = None;
        }
        if let Some(slot) = entry.slot_mut(size) {
            let cover = shown(slot, clock);
            // While the large one loads, or when there is none, the small one stands in.
            if cover != Cover::Loading && cover != Cover::Missing {
                return cover;
            }
            if size == CoverSize::Large
                && let Some(small @ Slot::Ready { .. }) = &mut entry.small
            {
                return shown(small, clock);
            }
            return cover;
        }
        *entry.slot_mut(size) = Some(Slot::Loading);
        let stand_in = match &mut entry.small {
            Some(small @ Slot::Ready { .. }) if size == CoverSize::Large => {
                Some(shown(small, clock))
            }
            _ => None,
        };
        self.local.push(CoverJob {
            request: request(),
            size,
        });
        stand_in.unwrap_or(Cover::Loading)
    }

    /// Turns finished lookups into textures, and keeps the textures within
    /// [`MAX_TEXTURE_BYTES`]. Call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        self.released = false;
        let found: Vec<Found> = self.results.try_iter().collect();
        for (key, size, answer) in found {
            self.store_answer(ctx, &key, size, answer);
        }
        self.evict();
        self.clock += 1;
    }

    /// Stores a found image, or a cover not found.
    #[cfg(test)]
    fn store(&mut self, ctx: &egui::Context, key: &str, size: CoverSize, image: Option<Decoded>) {
        let answer = image.map_or(Answer::NotFound, Answer::Image);
        self.store_answer(ctx, key, size, answer);
    }

    /// Stores the answer of a lookup. Only a cover still waited for is stored: one the cache
    /// gave up on, or already has, is not.
    fn store_answer(&mut self, ctx: &egui::Context, key: &str, size: CoverSize, answer: Answer) {
        if self.released {
            return;
        }
        let retry_at = Instant::now() + self.retry_delay;
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        let slot = entry.slot_mut(size);
        if !matches!(slot, Some(Slot::Loading)) {
            return;
        }
        *slot = Some(match answer {
            Answer::Unreachable => Slot::Retry { at: retry_at },
            Answer::Image(decoded) => {
                let [width, height] = decoded.image.resolution();
                Slot::Ready {
                    texture: ctx.load_texture(
                        format!("cover:{key}:{}", size.pixels()),
                        decoded.image,
                        TextureOptions::LINEAR,
                    ),
                    used: self.clock,
                    bytes: width * height * 4,
                    colour: decoded.colour,
                }
            }
            Answer::NotFound => Slot::Missing,
        });
        // A large cover serves the small requests too: the small texture is not needed.
        if size == CoverSize::Large
            && matches!(entry.large, Some(Slot::Ready { .. }))
            && matches!(entry.small, Some(Slot::Ready { .. }))
        {
            entry.small = None;
        }
    }

    /// Drops the least recently used textures beyond [`MAX_TEXTURE_BYTES`], but none drawn
    /// in the current frame.
    fn evict(&mut self) {
        let mut held = self.texture_bytes();
        if held <= MAX_TEXTURE_BYTES {
            return;
        }
        let mut ready: Vec<(u64, usize, String, CoverSize)> = Vec::new();
        for (key, entry) in &self.entries {
            for size in [CoverSize::Small, CoverSize::Large] {
                if let Some(Slot::Ready { used, bytes, .. }) = entry.slot(size)
                    && *used < self.clock
                {
                    ready.push((*used, *bytes, key.clone(), size));
                }
            }
        }
        ready.sort_unstable_by_key(|(used, ..)| *used);
        for (_, bytes, key, size) in ready {
            if held <= MAX_TEXTURE_BYTES {
                break;
            }
            if let Some(entry) = self.entries.get_mut(&key) {
                *entry.slot_mut(size) = None;
                if entry.is_empty() {
                    self.entries.remove(&key);
                }
            }
            held = held.saturating_sub(bytes);
        }
    }

    /// Drops every texture and forgets the covers ready or being looked for (for a minimised
    /// window). Answers that land meanwhile are dropped, since no frame comes to draw them;
    /// everything loads again when asked for.
    pub fn release(&mut self) {
        for entry in self.entries.values_mut() {
            for size in [CoverSize::Small, CoverSize::Large] {
                let slot = entry.slot_mut(size);
                if matches!(slot, Some(Slot::Ready { .. } | Slot::Loading)) {
                    *slot = None;
                }
            }
        }
        self.entries.retain(|_, entry| !entry.is_empty());
        // The waiting lookups would only be dropped when they land.
        self.local.remove(|_| true);
        self.online_jobs.remove(|job| !job.is_address());
        self.released = true;
    }

    /// Asks for the web address of the cover of a track's album (for Discord), through the same
    /// online thread, queue and pace as the covers; the answer comes back through
    /// [`Self::take_addresses`] under `key`.
    pub fn find_address(&self, key: &str, query: AddressQuery) {
        self.online_jobs.push(OnlineJob::Address {
            key: key.to_owned(),
            query,
        });
    }

    /// Drops the waiting address questions other than the one for `key` (the track playing
    /// now) and returns their keys. A question already being answered goes on.
    pub fn drop_addresses_except(&self, key: Option<&str>) -> Vec<String> {
        drop_other_addresses(&self.online_jobs, key)
    }

    /// The answers about covers' web addresses that have arrived. It reads no texture, so it
    /// may be called while the window is hidden.
    pub fn take_addresses(&self) -> Vec<AddressFound> {
        self.addresses.try_iter().collect()
    }

    fn slots(&self) -> impl Iterator<Item = &Slot> {
        self.entries.values().flat_map(Entry::slots)
    }

    /// Number of covers being looked for.
    pub fn pending(&self) -> usize {
        self.slots()
            .filter(|slot| matches!(slot, Slot::Loading))
            .count()
    }

    /// Number of textures held.
    pub fn textures(&self) -> usize {
        self.slots()
            .filter(|slot| matches!(slot, Slot::Ready { .. }))
            .count()
    }

    /// Bytes of the textures held.
    pub fn texture_bytes(&self) -> usize {
        self.slots()
            .map(|slot| match slot {
                Slot::Ready { bytes, .. } => *bytes,
                _ => 0,
            })
            .sum()
    }
}

impl Drop for CoverCache {
    fn drop(&mut self) {
        self.local.close();
        self.online_jobs.close();
    }
}

struct LocalWorker {
    jobs: Arc<Jobs<CoverJob>>,
    online_jobs: Arc<Jobs<OnlineJob>>,
    online: Arc<AtomicBool>,
    sender: Sender<Found>,
    repaint: Repaint,
}

impl LocalWorker {
    fn run(self) {
        while let Some(job) = self.jobs.pop() {
            if let Some(image) = local_cover_sized(&job.request.file, job.size) {
                self.answer(job, Answer::Image(image));
            } else if self.online.load(Ordering::Relaxed)
                && job.request.artist.is_some()
                && job.request.album.is_some()
            {
                self.online_jobs.push(OnlineJob::Picture(job));
            } else {
                self.answer(job, Answer::NotFound);
            }
        }
    }

    fn answer(&self, job: CoverJob, answer: Answer) {
        // The window may be gone; then nobody needs the answer.
        let _ = self.sender.send((job.request.key, job.size, answer));
        (self.repaint)();
    }
}

struct OnlineWorker {
    jobs: Arc<Jobs<OnlineJob>>,
    online: Arc<AtomicBool>,
    store: Option<CoverStore>,
    sender: Sender<Found>,
    address_sender: Sender<AddressFound>,
    repaint: Repaint,
}

impl OnlineWorker {
    fn run(self) {
        let mut connection: Option<(tokio::runtime::Runtime, OnlineClient)> = None;
        while let Some(job) = self.jobs.pop() {
            let CoverJob { request, size } = match job {
                OnlineJob::Picture(job) => job,
                OnlineJob::Address { key, query } => {
                    let answer = if self.online.load(Ordering::Relaxed) {
                        if connection.is_none() {
                            connection = connect();
                        }
                        match &connection {
                            Some((runtime, client)) => runtime
                                .block_on(client.try_cover_url(&CoverQuery {
                                    album_artist: &query.album_artist,
                                    album: query.album.as_deref(),
                                    artist: &query.artist,
                                    title: &query.title,
                                }))
                                .map_err(|_| ()),
                            None => Err(()),
                        }
                    } else {
                        Err(())
                    };
                    let _ = self.address_sender.send((key, answer));
                    (self.repaint)();
                    continue;
                }
            };
            let mut image = None;
            let mut unreachable = false;
            if self.online.load(Ordering::Relaxed)
                && let (Some(artist), Some(album)) = (&request.artist, &request.album)
            {
                let stored = self
                    .store
                    .as_ref()
                    .map_or(Stored::Unknown, |store| store.lookup(artist, album));
                match stored {
                    Stored::Image(bytes) => image = decode_sized(&bytes, size),
                    Stored::NotFound => {}
                    Stored::Unknown => {
                        if connection.is_none() {
                            connection = connect();
                        }
                        // No client could be made: like a service not reachable.
                        unreachable = connection.is_none();
                        if let Some((runtime, client)) = &connection {
                            match runtime.block_on(client.try_cover(artist, album)) {
                                Ok(Some(cover)) => {
                                    if let Some(store) = &self.store {
                                        store.store_image(artist, album, &cover.bytes);
                                    }
                                    image = decode_sized(&cover.bytes, size);
                                }
                                Ok(None) => {
                                    if let Some(store) = &self.store {
                                        store.store_not_found(artist, album);
                                    }
                                }
                                // Not reachable: nothing is written down, and the window asks
                                // again later.
                                Err(_) => unreachable = true,
                            }
                        }
                    }
                }
            }
            let answer = match image {
                Some(image) => Answer::Image(image),
                None if unreachable => Answer::Unreachable,
                None => Answer::NotFound,
            };
            let _ = self.sender.send((request.key, size, answer));
            (self.repaint)();
        }
    }
}

/// The runtime and client for the online lookups; nothing is sent until a cover is asked for.
fn connect() -> Option<(tokio::runtime::Runtime, OnlineClient)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .inspect_err(|error| log::error!("cannot start the online runtime: {error}"))
        .ok()?;
    let musicbrainz = parse_base_url(DEFAULT_MUSICBRAINZ_URL).ok()?;
    let coverart = parse_base_url(DEFAULT_COVERART_URL).ok()?;
    let client = OnlineClient::new(musicbrainz, coverart)
        .inspect_err(|error| log::error!("cannot create the online client: {error}"))
        .ok()?
        // The covers found are kept on disk by the cover store; a copy in memory is waste.
        .with_image_cache_bytes(ONLINE_IMAGE_CACHE_BYTES);
    Some((runtime, client))
}

impl CoverCache {
    /// The deep main colour of the cover `key`, once it is loaded (at either size).
    pub fn colour(&self, key: &str) -> Option<Color32> {
        let entry = self.entries.get(key)?;
        [CoverSize::Large, CoverSize::Small]
            .into_iter()
            .find_map(|size| match entry.slot(size) {
                Some(Slot::Ready { colour, .. }) => Some(*colour),
                _ => None,
            })
    }
}

/// A decoded cover: the square texture image and a deep version of its main colour.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub image: ColorImage,
    pub colour: Color32,
}

/// The embedded picture of `file`, or else the image file next to it, decoded large.
pub fn local_cover(file: &Path) -> Option<Decoded> {
    local_cover_sized(file, CoverSize::Large)
}

/// The embedded picture of `file`, or else the image file next to it, decoded at `size`.
pub fn local_cover_sized(file: &Path, size: CoverSize) -> Option<Decoded> {
    if let Some(image) = embedded_cover(file).and_then(|cover| decode_sized(&cover.bytes, size)) {
        return Some(image);
    }
    let path = folder_cover(file)?;
    let too_big = std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > MAX_FILE_BYTES);
    if too_big {
        return None;
    }
    let bytes = std::fs::read(&path)
        .inspect_err(|error| log::debug!("cannot read {}: {error}", path.display()))
        .ok()?;
    decode_sized(&bytes, size)
}

/// Decodes image bytes into a large square texture image, if they are a recognised format.
pub fn decode(bytes: &[u8]) -> Option<Decoded> {
    decode_sized(bytes, CoverSize::Large)
}

/// Decodes image bytes into a square texture image of `size`, if they are a recognised image
/// format. A big image waits for any other big one to be decoded first.
// The `image` crate (0.25, zune-jpeg) cannot decode a JPEG at a reduced scale, so a big
// picture is decoded whole and then scaled down.
pub fn decode_sized(bytes: &[u8], size: CoverSize) -> Option<Decoded> {
    sniff_image_type(bytes)?;
    let (width, height) = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .inspect_err(|error| log::debug!("cannot read a cover's size: {error}"))
        .ok()?;
    let _big = (u64::from(width) * u64::from(height) > BIG_IMAGE_PIXELS)
        .then(|| BIG_DECODE.lock().unwrap_or_else(PoisonError::into_inner));
    let image = image::load_from_memory(bytes)
        .inspect_err(|error| log::debug!("cannot decode a cover: {error}"))
        .ok()?;
    let side = size.pixels();
    let square = image
        .resize_to_fill(side, side, image::imageops::FilterType::Triangle)
        .to_rgba8();
    drop(image);
    let pixels = [square.width() as usize, square.height() as usize];
    let colour = deep_colour(square.pixels().map(|pixel| pixel.0));
    Some(Decoded {
        image: ColorImage::from_rgba_unmultiplied(pixels, square.as_raw()),
        colour,
    })
}

/// The main colour of some pixels (an average that favours saturated pixels), made deep:
/// saturated but dark, so that white text stays readable on it.
pub fn deep_colour(pixels: impl Iterator<Item = [u8; 4]>) -> Color32 {
    let (mut r, mut g, mut b, mut total) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
    for [pr, pg, pb, _] in pixels {
        let (fr, fg, fb) = (f32::from(pr), f32::from(pg), f32::from(pb));
        let max = fr.max(fg).max(fb);
        let min = fr.min(fg).min(fb);
        let weight = 0.1 + (max - min) / 255.0;
        r += fr * weight;
        g += fg * weight;
        b += fb * weight;
        total += weight;
    }
    if total <= 0.0 {
        return Color32::BLACK;
    }
    let average = egui::Rgba::from_srgba_unmultiplied(
        (r / total) as u8,
        (g / total) as u8,
        (b / total) as u8,
        255,
    );
    let mut hsva = egui::ecolor::HsvaGamma::from(average);
    hsva.s = hsva.s.clamp(0.45, 0.85);
    hsva.v = 0.36;
    Color32::from(hsva)
}

/// Takes the address questions other than the one for `key` out of `jobs`; returns their keys.
fn drop_other_addresses(jobs: &Jobs<OnlineJob>, key: Option<&str>) -> Vec<String> {
    jobs.remove(|job| match job {
        OnlineJob::Address { key: asked, .. } => Some(asked.as_str()) != key,
        OnlineJob::Picture(_) => false,
    })
    .into_iter()
    .filter_map(|job| match job {
        OnlineJob::Address { key, .. } => Some(key),
        OnlineJob::Picture(_) => None,
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageFormat;

    fn request(key: &str) -> CoverRequest {
        CoverRequest {
            key: key.to_owned(),
            file: PathBuf::from("/m/a.mp3"),
            artist: None,
            album: None,
        }
    }

    /// A plain decoded cover of `size`.
    fn decoded(size: CoverSize) -> Decoded {
        let side = size.pixels() as usize;
        Decoded {
            image: ColorImage::filled([side, side], Color32::RED),
            colour: Color32::DARK_RED,
        }
    }

    /// Asks for `key` at `size` and stores a decoded answer at once, as a worker would.
    fn load(cache: &mut CoverCache, ctx: &egui::Context, key: &str, size: CoverSize) {
        cache.get_sized(key, size, || request(key));
        cache.store(ctx, key, size, Some(decoded(size)));
    }

    /// A cache whose workers take no job: the tests store the answers themselves.
    fn offline_cache() -> CoverCache {
        let cache = CoverCache::new(false, Arc::new(|| {}), None);
        cache.local.close();
        cache
    }

    #[test]
    fn only_real_images_are_decoded() {
        let png = crate::fixture::cover_bytes(100.0, 0, 50, ImageFormat::Png).unwrap();
        let decoded = decode(&png).unwrap();
        assert_eq!(decoded.image.resolution(), [COVER_PIXELS as usize; 2]);
        let small = decode_sized(&png, CoverSize::Small).unwrap();
        assert_eq!(small.image.resolution(), [SMALL_COVER_PIXELS as usize; 2]);
        let [r, g, b, _] = decoded.colour.to_array();
        assert!(
            r.max(g).max(b) < 110,
            "the colour is deep: {:?}",
            decoded.colour
        );
        assert!(decode(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_none());
        assert!(decode(b"\x89PNG\r\n\x1a\nbut broken").is_none());
        assert!(decode(b"").is_none());
    }

    #[test]
    fn local_covers_come_from_the_tags_or_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        crate::fixture::write_library(dir.path(), false).unwrap();
        let embedded = dir.path().join("The Velvet Hours/Midnight Avenue/01.wav");
        let folder = dir.path().join("Aurora Fields/Northern Lights/02.wav");
        let jpeg = dir.path().join("Compilations/Blue Monday Sessions/03.wav");
        let none = dir.path().join("Neon Bloom/Electric Garden/01.wav");
        assert!(local_cover(&embedded).is_some());
        assert!(local_cover(&folder).is_some());
        assert!(local_cover(&jpeg).is_some());
        assert!(local_cover(&none).is_none());
    }

    #[test]
    fn the_cache_loads_textures_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        crate::fixture::write_library(dir.path(), false).unwrap();
        let ctx = egui::Context::default();
        let mut cache = CoverCache::new(false, Arc::new(|| {}), None);
        let request = |key: &str, file: &str| CoverRequest {
            key: key.to_owned(),
            file: dir.path().join(file),
            artist: Some("Neon Bloom".to_owned()),
            album: Some("Electric Garden".to_owned()),
        };
        let with = request("with", "Aurora Fields/Northern Lights/01.wav");
        let without = request("without", "Neon Bloom/Electric Garden/01.wav");
        assert_eq!(cache.get("with", || with.clone()), Cover::Loading);
        assert_eq!(
            cache.get_small("without", || without.clone()),
            Cover::Loading
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while cache.pending() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            cache.poll(&ctx);
        }
        let Cover::Ready(texture) = cache.get("with", || unreachable!()) else {
            panic!("the cover is ready");
        };
        assert_eq!(texture.size, egui::vec2(320.0, 320.0));
        assert_eq!(
            cache.get_small("without", || unreachable!()),
            Cover::Missing,
            "offline"
        );
        assert_eq!(cache.textures(), 1);
        assert_eq!(cache.texture_bytes(), 320 * 320 * 4);
        assert!(cache.colour("with").is_some());
    }

    #[test]
    fn the_textures_are_bounded_by_bytes_least_recently_used_first() {
        let ctx = egui::Context::default();
        let mut cache = offline_cache();
        let large = 320 * 320 * 4;
        let fit = MAX_TEXTURE_BYTES / large;
        for index in 0..fit + 5 {
            load(
                &mut cache,
                &ctx,
                &format!("album {index}"),
                CoverSize::Large,
            );
            // One frame per cover, so that each is older than the next.
            cache.poll(&ctx);
        }
        assert!(cache.texture_bytes() <= MAX_TEXTURE_BYTES);
        assert_eq!(cache.textures(), fit);
        // The oldest went; the newest stay.
        assert_eq!(cache.get("album 0", || request("album 0")), Cover::Loading);
        let newest = format!("album {}", fit + 4);
        assert!(matches!(
            cache.get(&newest, || unreachable!()),
            Cover::Ready(_)
        ));
    }

    #[test]
    fn a_cover_drawn_in_this_frame_is_never_dropped() {
        let ctx = egui::Context::default();
        let mut cache = offline_cache();
        let large = 320 * 320 * 4;
        let fit = MAX_TEXTURE_BYTES / large;
        // All of them drawn in the same frame: more than the bound, and none may go yet.
        for index in 0..fit + 5 {
            load(
                &mut cache,
                &ctx,
                &format!("album {index}"),
                CoverSize::Large,
            );
        }
        cache.poll(&ctx);
        assert_eq!(cache.textures(), fit + 5);
        // Next frame only the first is drawn again: it stays, older ones go.
        assert!(matches!(
            cache.get("album 0", || unreachable!()),
            Cover::Ready(_)
        ));
        cache.poll(&ctx);
        assert!(cache.texture_bytes() <= MAX_TEXTURE_BYTES);
        assert!(matches!(
            cache.get("album 0", || unreachable!()),
            Cover::Ready(_)
        ));
    }

    #[test]
    fn a_small_request_uses_the_large_cover() {
        let ctx = egui::Context::default();
        let mut cache = offline_cache();
        load(&mut cache, &ctx, "album", CoverSize::Small);
        let Cover::Ready(small) = cache.get_small("album", || unreachable!()) else {
            panic!("ready");
        };
        assert_eq!(small.size, egui::vec2(128.0, 128.0));
        // The large one is asked for; the small one stands in while it loads.
        assert_eq!(cache.get("album", || request("album")), Cover::Ready(small));
        cache.store(
            &ctx,
            "album",
            CoverSize::Large,
            Some(decoded(CoverSize::Large)),
        );
        let Cover::Ready(large) = cache.get_small("album", || unreachable!()) else {
            panic!("ready");
        };
        assert_eq!(large.size, egui::vec2(320.0, 320.0));
        // The small texture is let go: the large one serves both.
        assert_eq!(cache.textures(), 1);
        assert_eq!(cache.texture_bytes(), 320 * 320 * 4);
    }

    #[test]
    fn release_drops_the_textures_and_makes_none_until_asked_again() {
        let ctx = egui::Context::default();
        let mut cache = offline_cache();
        load(&mut cache, &ctx, "ready", CoverSize::Large);
        cache.get_small("loading", || request("loading"));
        cache.release();
        assert_eq!(cache.textures(), 0);
        assert_eq!(cache.texture_bytes(), 0);
        assert_eq!(cache.pending(), 0, "the lookup under way is forgotten");
        // An answer landing while minimised makes no texture.
        cache.store(
            &ctx,
            "loading",
            CoverSize::Small,
            Some(decoded(CoverSize::Small)),
        );
        assert_eq!(cache.textures(), 0);
        // Shown again: it is looked for again when drawn.
        let mut asked = false;
        assert_eq!(
            cache.get_small("loading", || {
                asked = true;
                request("loading")
            }),
            Cover::Loading
        );
        assert!(asked);
        cache.store(
            &ctx,
            "loading",
            CoverSize::Small,
            Some(decoded(CoverSize::Small)),
        );
        assert!(matches!(
            cache.get_small("loading", || unreachable!()),
            Cover::Ready(_)
        ));
        // The released one loads again when asked for.
        let mut asked = false;
        assert_eq!(
            cache.get("ready", || {
                asked = true;
                request("ready")
            }),
            Cover::Loading
        );
        assert!(asked);
    }

    #[test]
    fn unreachable_services_are_asked_again_after_a_while() {
        let ctx = egui::Context::default();
        let mut cache = offline_cache();
        cache.get("away", || request("away"));
        cache.store_answer(&ctx, "away", CoverSize::Large, Answer::Unreachable);
        assert_eq!(
            cache.get("away", || unreachable!()),
            Cover::Missing,
            "waits"
        );
        // Once the delay is over it is looked for again.
        cache.retry_delay = Duration::ZERO;
        cache.get("later", || request("later"));
        cache.store_answer(&ctx, "later", CoverSize::Large, Answer::Unreachable);
        let mut asked = false;
        assert_eq!(
            cache.get("later", || {
                asked = true;
                request("later")
            }),
            Cover::Loading
        );
        assert!(asked);
        // Not found is for good.
        cache.store(&ctx, "later", CoverSize::Large, None);
        assert_eq!(cache.get("later", || unreachable!()), Cover::Missing);
    }

    #[test]
    fn a_large_cover_not_found_shows_the_small_one() {
        let ctx = egui::Context::default();
        let mut cache = offline_cache();
        load(&mut cache, &ctx, "album", CoverSize::Small);
        cache.get("album", || request("album"));
        cache.store(&ctx, "album", CoverSize::Large, None);
        assert!(matches!(
            cache.get("album", || unreachable!()),
            Cover::Ready(_)
        ));
    }

    #[test]
    fn a_track_change_drops_the_other_address_questions() {
        let jobs: Arc<Jobs<OnlineJob>> = Jobs::with_urgent(OnlineJob::is_address);
        let question = |key: &str| OnlineJob::Address {
            key: key.to_owned(),
            query: AddressQuery {
                album_artist: "A".to_owned(),
                album: Some(key.to_owned()),
                artist: "A".to_owned(),
                title: "T".to_owned(),
            },
        };
        jobs.push(question("old"));
        jobs.push(OnlineJob::Picture(CoverJob {
            request: request("picture"),
            size: CoverSize::Small,
        }));
        jobs.push(question("older"));
        jobs.push(question("now"));
        let mut dropped = drop_other_addresses(&jobs, Some("now"));
        dropped.sort();
        assert_eq!(dropped, ["old", "older"]);
        // The question for the track playing now and the picture stay.
        let left: Vec<String> = std::iter::from_fn(|| {
            let pending = jobs.pending.lock().unwrap().len();
            (pending > 0).then(|| match jobs.pop() {
                Some(OnlineJob::Address { key, .. }) => key,
                Some(OnlineJob::Picture(job)) => job.request.key,
                None => String::new(),
            })
        })
        .collect();
        assert_eq!(left, ["now", "picture"]);
        // Nothing playing: every question goes.
        jobs.push(question("x"));
        assert_eq!(drop_other_addresses(&jobs, None), ["x"]);
    }

    #[test]
    fn address_questions_go_before_pictures_and_the_newest_first() {
        let jobs: Arc<Jobs<OnlineJob>> = Jobs::with_urgent(OnlineJob::is_address);
        let question = |key: &str| OnlineJob::Address {
            key: key.to_owned(),
            query: AddressQuery {
                album_artist: "A".to_owned(),
                album: Some(key.to_owned()),
                artist: "A".to_owned(),
                title: "T".to_owned(),
            },
        };
        let picture = |key: &str| {
            OnlineJob::Picture(CoverJob {
                request: request(key),
                size: CoverSize::Large,
            })
        };
        jobs.push(question("first question"));
        for key in ["picture 1", "picture 2", "picture 3"] {
            jobs.push(picture(key));
        }
        jobs.push(question("second question"));
        jobs.push(picture("picture 4"));
        let order: Vec<String> = std::iter::from_fn(|| {
            let pending = jobs.pending.lock().unwrap().len();
            (pending > 0).then(|| match jobs.pop() {
                Some(OnlineJob::Address { key, .. }) => key,
                Some(OnlineJob::Picture(job)) => job.request.key,
                None => String::new(),
            })
        })
        .collect();
        assert_eq!(
            order,
            [
                "second question",
                "first question",
                "picture 4",
                "picture 3",
                "picture 2",
                "picture 1"
            ]
        );
    }
}
