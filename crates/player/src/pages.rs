//! The pages of the main area, the welcome screen and the small windows.
//! Long lists and grids only draw what is visible.

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Id, Layout, Margin, Popup, Rect,
    Response, RichText, Role, ScrollArea, Sense, Stroke, Ui, UiBuilder, Vec2, WidgetInfo,
    load::SizedTexture, pos2, vec2,
};
use rustmusic_core::models::{Album, Artist, Track};

use crate::app::{LibraryView, ListId, Page, PlayerApp};
use crate::bar::PILL_SPACE;
use crate::covers::{Cover, CoverRequest};
use crate::formats::{self, count, format_duration, format_total, group_thousands};
use crate::layout::{self, PAGE_TOP};
use crate::licences;
use crate::settings::Theme;
use crate::theme::{CARD_RADIUS, PANEL_RADIUS, Palette, ROW_RADIUS, THUMB_RADIUS, Weight, font};
use crate::update::state::{UpdateNotice, UpdateStatus};
use crate::update::{Outcome, RELEASES_PAGE};
use crate::views::{TrackColumn, track_artist};
use crate::widgets::{self, Icon, IconLook};

/// Height of a track row.
const ROW_HEIGHT: f32 = 44.0;
/// Height of a row of an album's track list.
const ALBUM_ROW_HEIGHT: f32 = 50.0;
/// Width of the number column of an album's track list (the title starts after it).
const NUMBER_COLUMN: f32 = 48.0;
/// Height of a two-line row (search results, artists).
const TALL_ROW_HEIGHT: f32 = 56.0;
/// Room kept at the right end of a track row for its "more" button.
const MORE_WIDTH: f32 = 40.0;
/// Most results of each kind shown by the search page.
const SEARCH_ARTISTS: usize = 8;
const SEARCH_ALBUMS: usize = 12;
const SEARCH_TRACKS: usize = 100;
/// Width of the window with the licences.
const LICENCES_WIDTH: f32 = 640.0;
/// Height of the window with the licences, as a share of the player's window.
const LICENCES_HEIGHT_SHARE: f32 = 0.7;
/// Room left under the last row of every page, so that it can be scrolled out from under the
/// floating player.
pub const BOTTOM_ROOM: f32 = PILL_SPACE + 28.0;

/// The layout of a grid of album cards.
#[derive(Debug, Clone, Copy)]
pub struct Grid {
    pub columns: usize,
    pub card: f32,
    pub gap: f32,
    pub row_height: f32,
    pub rows: usize,
    pub count: usize,
}

impl Grid {
    /// Height of the text under a card's cover.
    const TEXT: f32 = 58.0;

    /// A grid `width` wide: cells of about 210 points (at least 150), stretched so that each
    /// row fills the width.
    pub fn new(width: f32, count: usize) -> Self {
        Self::with_cells(width, count, 210.0, 150.0)
    }

    /// A grid `width` wide whose cells aim for `target` points, at least `min`, stretched so
    /// that each row fills the width.
    pub fn with_cells(width: f32, count: usize, target: f32, min: f32) -> Self {
        let layout::Columns {
            count: columns,
            width: card,
            gap,
        } = layout::grid_columns(width, target, min, 24.0);
        Self {
            columns,
            card,
            gap,
            row_height: card + Self::TEXT + gap,
            rows: count.div_ceil(columns),
            count,
        }
    }

    pub fn height(&self) -> f32 {
        (self.rows as f32 * self.row_height - self.gap).max(0.0)
    }

    /// The rows that intersect `top..bottom` (relative to the top of the grid).
    pub fn visible_rows(&self, top: f32, bottom: f32) -> Range<usize> {
        let first = (top / self.row_height).floor().max(0.0) as usize;
        let last = ((bottom / self.row_height).ceil().max(0.0) as usize).min(self.rows);
        first.min(last)..last
    }

    /// Takes the room of the grid, and returns the cards of the rows in view with their places.
    pub(crate) fn show(self, ui: &mut Ui) -> impl Iterator<Item = (usize, Rect)> + use<> {
        let size = vec2(ui.available_width(), self.height());
        let (area, _) = ui.allocate_exact_size(size, Sense::hover());
        let view = ui.clip_rect();
        let rows = self.visible_rows(view.top() - area.top(), view.bottom() - area.top());
        let cards = rows.start * self.columns..(rows.end * self.columns).min(self.count);
        cards.map(move |index| (index, self.card_rect(area.min, index)))
    }

    pub fn card_rect(&self, origin: egui::Pos2, index: usize) -> Rect {
        let (row, column) = (index / self.columns, index % self.columns);
        let min = origin
            + vec2(
                column as f32 * (self.card + self.gap),
                row as f32 * self.row_height,
            );
        Rect::from_min_size(min, vec2(self.card, self.card + Self::TEXT))
    }
}

/// Rows of a list that intersect `top..bottom`.
fn visible_rows(top: f32, bottom: f32, row_height: f32, total: usize) -> Range<usize> {
    let first = (top / row_height).floor().max(0.0) as usize;
    let last = ((bottom / row_height).ceil().max(0.0) as usize).min(total);
    first.min(last)..last
}

/// What to find the cover of an album with.
pub fn album_cover_request(album: &Album) -> CoverRequest {
    CoverRequest {
        key: album.id.clone(),
        file: album
            .tracks
            .first()
            .map(|track| Path::new(&track.path).to_path_buf())
            .unwrap_or_default(),
        artist: Some(album.artist.clone()),
        album: Some(album.name.clone()),
    }
}

/// The key the cover of a track without an album is kept under.
pub(crate) fn track_cover_key(track: &Track) -> String {
    format!("track:{}", track.id)
}

/// What to find the cover of a track without an album with.
fn track_cover_request(track: &Track) -> CoverRequest {
    CoverRequest {
        key: track_cover_key(track),
        file: Path::new(&track.path).to_path_buf(),
        artist: track
            .album_artist
            .as_ref()
            .or(track.artist.as_ref())
            .map(ToString::to_string),
        album: track.album.as_ref().map(ToString::to_string),
    }
}

/// A colour for an artist's avatar, always the same for a name.
fn avatar_colour(name: &str) -> Color32 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    let hue = (hash % 360) as f32 / 360.0;
    egui::ecolor::Hsva::new(hue, 0.38, 0.62, 1.0).into()
}

/// The first letter of a name, for an avatar.
fn initial(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".to_owned())
}

fn paint_avatar(ui: &Ui, center: egui::Pos2, radius: f32, name: &str) {
    let painter = ui.painter();
    painter.circle_filled(center, radius, avatar_colour(name));
    painter.text(
        center,
        Align2::CENTER_CENTER,
        initial(name),
        FontId::proportional(radius * 0.9),
        Color32::from_rgb(0x15, 0x15, 0x18),
    );
}

/// The eyebrow of an album card: its genre and year, or "Album".
pub(crate) fn album_eyebrow(album: &Album) -> String {
    genre_and_year(album).unwrap_or_else(|| "Album".to_owned())
}

/// An album's genre and year ("Jazz · 2014"), leaving out what is missing.
fn genre_and_year(album: &Album) -> Option<String> {
    let genre = album
        .tracks
        .iter()
        .find_map(|track| track.genre.as_deref())
        .filter(|genre| !genre.trim().is_empty());
    let parts: Vec<String> = genre
        .map(str::to_owned)
        .into_iter()
        .chain(album.year.map(|year| year.to_string()))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A clickable full-width row at `rect`, named `label`; the caller paints it. Hover and
/// selection are rounded fills.
pub(crate) fn row_at(ui: &Ui, rect: Rect, id: Id, label: &str, selected: bool) -> Response {
    let palette = widgets::palette(ui);
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    let fill = if selected {
        Some(palette.selected)
    } else if response.hovered() {
        Some(palette.hover)
    } else {
        None
    };
    if let Some(fill) = fill {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(ROW_RADIUS), fill);
    }
    response
}

/// Which columns a track row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowKind {
    /// Number, title (and artist when it is not the album's), duration.
    Album,
    /// Title, artist, album, duration.
    Table,
    /// Title over artist and album, duration.
    Simple,
    /// A small cover, title over artist (the shelf of the home page); with a hairline under
    /// it unless it is the last of its column.
    Compact { hairline: bool },
}

/// What the "more" menu of a track asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TrackAction {
    Play,
    PlayNext,
    AddToQueue,
    GoToAlbum(String),
    GoToArtist(String),
    ShowFile,
}

/// The menu item that shows a track's file, under the name people know the program by.
pub const SHOW_FILE: &str = if cfg!(windows) {
    "Show in Explorer"
} else if cfg!(target_os = "macos") {
    "Show in Finder"
} else {
    "Show in Folder"
};

/// The items of a track's "more" menu. The album and artist items are only there when the
/// track has them.
fn track_menu(ui: &mut Ui, album: Option<&str>, artist: Option<&str>) -> Option<TrackAction> {
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut action = None;
    if widgets::menu_item(ui, "Play").clicked() {
        action = Some(TrackAction::Play);
    }
    if widgets::menu_item(ui, "Play Next").clicked() {
        action = Some(TrackAction::PlayNext);
    }
    if widgets::menu_item(ui, "Add to Queue").clicked() {
        action = Some(TrackAction::AddToQueue);
    }
    if album.is_some() || artist.is_some() {
        widgets::menu_separator(ui);
    }
    if let Some(album) = album
        && widgets::menu_item(ui, "Go to Album").clicked()
    {
        action = Some(TrackAction::GoToAlbum(album.to_owned()));
    }
    if let Some(artist) = artist
        && widgets::menu_item(ui, "Go to Artist").clicked()
    {
        action = Some(TrackAction::GoToArtist(artist.to_owned()));
    }
    widgets::menu_separator(ui);
    if widgets::menu_item(ui, SHOW_FILE).clicked() {
        action = Some(TrackAction::ShowFile);
    }
    action
}

/// The x ranges of the tracks table columns inside a row of width `width`.
fn table_columns(width: f32) -> [(f32, f32); 4] {
    let pad = 14.0;
    let duration_width = 72.0;
    let rest = (width - duration_width - pad * 2.0).max(60.0);
    let title = rest * 0.4;
    let artist = rest * 0.29;
    let album = rest - title - artist;
    let x0 = pad;
    [
        (x0, x0 + title - 12.0),
        (x0 + title, x0 + title + artist - 12.0),
        (x0 + title + artist, x0 + title + artist + album - 12.0),
        (x0 + rest, x0 + rest + duration_width),
    ]
}

/// A large page title (bold, display size, slightly tight), `size` points.
fn large_title(ui: &mut Ui, text: &str, size: f32) {
    ui.label(
        RichText::new(text)
            .font(font(Weight::Display, size))
            .extra_letter_spacing(-0.5),
    );
}

/// Lays out `text` wrapped to `width`, on at most `rows` lines (the last one cut with `…`).
fn wrapped(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
    rows: usize,
    letter_spacing: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &formats::visual_order(text),
        0.0,
        egui::text::TextFormat {
            font_id: font,
            extra_letter_spacing: letter_spacing,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: width.max(1.0),
        max_rows: rows,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    painter.layout_job(job)
}

/// Gives painted text a place in the accessibility tree (for screen readers and tests).
fn text_node(ui: &Ui, rect: Rect, id: Id, text: &str) {
    ui.interact(rect, id, Sense::hover())
        .widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
}

/// The title of a page; an album or an artist is titled by its name instead.
pub(crate) fn page_title(page: &Page) -> &'static str {
    match page {
        Page::Home => "Home",
        Page::RecentlyAdded => "Recently Added",
        Page::Albums => "Albums",
        Page::Artists => "Artists",
        Page::Tracks => "Tracks",
        Page::Flacora => "Flacora",
        Page::Settings => "Settings",
        Page::Search => "Search",
        Page::Album(_) => "Album",
        Page::Artist(_) => "Artist",
    }
}

/// Shows a page that scrolls down, with `reach` and room inside as [`PlayerApp::page_reach`]
/// says, and room at its end for the floating player.
pub(crate) fn scroll_page<R>(
    ui: &mut Ui,
    salt: impl egui::AsIdSalt,
    (reach, padding): (Margin, Margin),
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::containers::scroll_area::ScrollAreaOutput<R> {
    widgets::edge_scroll(ui, reach, padding, |ui, margin| {
        ScrollArea::vertical()
            .id_salt(salt)
            .auto_shrink([false, false])
            .content_margin(margin)
            .show(ui, |ui| {
                let result = add_contents(ui);
                ui.add_space(BOTTOM_ROOM);
                result
            })
    })
}

impl PlayerApp {
    /// The small cover of a track: that of its album, so that it is kept once, or its own when
    /// it has no album.
    pub(crate) fn track_cover(&mut self, track: &Track) -> Cover {
        let library = self.library.as_deref();
        match library.and_then(|library| library.album_of(track)) {
            Some(album) => self
                .covers
                .get_small(&album.id, || album_cover_request(album)),
            None => self
                .covers
                .get_small(&track_cover_key(track), || track_cover_request(track)),
        }
    }

    // ----- Welcome -----

    pub(crate) fn welcome(&mut self, ui: &mut Ui) {
        let palette = widgets::palette(ui);
        let mut choose = false;
        let mut flacora = false;
        egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ui, |ui| {
                let top = ((ui.available_height() - 420.0) / 2.0).max(24.0);
                ui.add_space(top);
                ui.vertical_centered(|ui| {
                    if let Some(icon) = &self.icon {
                        ui.add(
                            egui::Image::from_texture(SizedTexture::from_handle(icon))
                                .fit_to_exact_size(Vec2::splat(132.0)),
                        );
                    }
                    ui.add_space(22.0);
                    ui.label(
                        RichText::new("Welcome to RustMusic")
                            .font(font(Weight::Display, 34.0))
                            .extra_letter_spacing(-0.5),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Choose the folder that holds your music, and RustMusic will show your albums and play them.",
                        )
                        .size(16.0)
                        .color(palette.weak_text),
                    );
                    ui.add_space(30.0);
                    if widgets::pill_button(
                        ui,
                        Some(Icon::Folder),
                        "Choose music folder…",
                        "Choose music folder…",
                        true,
                    )
                    .clicked()
                    {
                        choose = true;
                    }
                    // Flacora needs no music folder: it can be opened from here too.
                    ui.add_space(10.0);
                    if widgets::pill_button(ui, Some(Icon::Flacora), "Flacora", "Flacora", false)
                        .clicked()
                    {
                        flacora = true;
                    }
                    if let Some(message) = &self.welcome_message {
                        ui.add_space(18.0);
                        ui.label(RichText::new(message).color(palette.warning));
                    }
                });
            });
        if choose {
            self.choose_folder();
        } else if flacora {
            self.open_root(Page::Flacora);
        }
    }

    // ----- Main area -----

    /// Draws the page and returns the whole main area (for the floating player).
    pub(crate) fn main_area(&mut self, ui: &mut Ui) -> Rect {
        let area = ui.available_rect_before_wrap();
        let margin = layout::page_margin(area.width());
        self.page_area = Some(area);
        self.page_margin = margin;
        let side = margin as i8;
        let top = if self.page_flows() { 0.0 } else { PAGE_TOP };
        egui::CentralPanel::default()
            .frame(Frame::new().inner_margin(Margin {
                left: side,
                right: side,
                top: top as i8,
                bottom: 0,
            }))
            .show(ui, |ui| {
                // Each tab keeps how far its pages are scrolled.
                ui.push_id(self.tabs.active_id(), |ui| self.page_contents(ui));
            });
        area
    }

    fn page_contents(&mut self, ui: &mut Ui) {
        let Some(library) = self.library.clone() else {
            if self.page == Page::Flacora {
                self.page_head(ui);
                self.flacora_page(ui);
                return;
            }
            let palette = widgets::palette(ui);
            ui.add_space(PAGE_TOP + 48.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("Reading your music folder…")
                        .size(17.0)
                        .color(palette.weak_text),
                );
            });
            return;
        };
        match self.page.clone() {
            Page::Home => self.home_page(ui, &library),
            Page::RecentlyAdded => {
                let albums: Vec<&Album> = library.recent_albums().map(Arc::as_ref).collect();
                self.albums_grid(ui, &albums, "recent-grid");
            }
            Page::Albums => {
                let albums = &library.loaded.library.albums;
                let albums: Vec<&Album> = albums.iter().map(Arc::as_ref).collect();
                self.albums_grid(ui, &albums, "albums-grid");
            }
            Page::Artists => self.artists_page(ui, &library),
            Page::Tracks => {
                self.page_head(ui);
                self.tracks_page(ui, &library);
            }
            Page::Flacora => {
                self.page_head(ui);
                self.flacora_page(ui);
            }
            Page::Settings => self.settings_page(ui, &library),
            Page::Search => self.search_page(ui, &library),
            Page::Album(id) => self.album_page(ui, &library, &id),
            Page::Artist(id) => self.artist_page(ui, &library, &id),
        }
    }

    /// Whether the page scrolls as one piece, title included, under the bar at the top of the
    /// window. The others keep their title and what is under it in place, above their list.
    fn page_flows(&self) -> bool {
        !matches!(self.page, Page::Tracks | Page::Flacora)
    }

    /// How far a page's scroll area reaches past the space it is given, to the edges of the
    /// page area (so that its bar is there, clear of the rows), and the room it keeps inside:
    /// at the sides, and at the top for the bar of the window.
    pub(crate) fn page_reach(&self) -> (Margin, Margin) {
        let side = Margin::symmetric(self.page_margin.round() as i8, 0);
        let top = if self.page_flows() { PAGE_TOP } else { 0.0 };
        (
            Margin { bottom: 0, ..side },
            Margin {
                top: top as i8,
                bottom: 0,
                ..side
            },
        )
    }

    /// The title of the page, with the button that scans the music folder again.
    pub(crate) fn page_head(&mut self, ui: &mut Ui) {
        let title = page_title(&self.page);
        let size = layout::title_size(ui.available_width());
        let mut rescan = false;
        ui.horizontal(|ui| {
            ui.set_min_height(48.0);
            large_title(ui, title, size);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_enabled_ui(self.loader.is_none(), |ui| {
                    let label = "Rescan the music folder";
                    rescan = widgets::icon_button(ui, Icon::Rescan, label, 34.0, IconLook::Plain)
                        .clicked();
                });
            });
        });
        ui.add_space(10.0);
        if rescan {
            self.rescan();
        }
    }

    /// An artist's picture in a circle: the cover of one of their albums, or their initial.
    pub(crate) fn paint_artist_picture(
        &mut self,
        ui: &Ui,
        rect: Rect,
        name: &str,
        album: Option<&Album>,
    ) {
        let palette = widgets::palette(ui);
        let radius = rect.width() / 2.0;
        let cover = album.map_or(Cover::Missing, |album| {
            self.covers.get(&album.id, || album_cover_request(album))
        });
        match cover {
            Cover::Ready(texture) => {
                if rect.width() >= 100.0 {
                    let rounding = radius.min(255.0) as u8;
                    widgets::paint_shadow(ui.painter(), rect, rounding, 18, &palette);
                }
                egui::Image::from_texture(texture)
                    .corner_radius(CornerRadius::same(radius.min(255.0) as u8))
                    .paint_at(ui, rect);
            }
            Cover::Loading => {
                ui.painter()
                    .circle_filled(rect.center(), radius, palette.placeholder);
            }
            Cover::Missing => paint_avatar(ui, rect.center(), radius, name),
        }
        ui.painter().circle_stroke(
            rect.center(),
            radius - 0.5,
            Stroke::new(1.0, palette.separator),
        );
    }

    // ----- Albums -----

    /// A grid of album cards that fills the page (the albums, the recently added).
    fn albums_grid(&mut self, ui: &mut Ui, albums: &[&Album], salt: &str) {
        let scrolled = scroll_page(ui, salt, self.page_reach(), |ui| {
            self.page_head(ui);
            if albums.is_empty() {
                empty_message(
                    ui,
                    "No albums yet. Albums appear when your files carry album tags.",
                );
                return;
            }
            self.album_cards(ui, albums);
        });
        self.page_scroll_rect = Some(scrolled.inner_rect);
    }

    /// A grid of album cards; only the rows in view are drawn.
    fn album_cards(&mut self, ui: &mut Ui, albums: &[&Album]) {
        let grid = Grid::new(ui.available_width(), albums.len());
        let mut chosen = None;
        for (index, rect) in grid.show(ui) {
            let Some(album) = albums.get(index) else {
                continue;
            };
            match self.album_card(ui, rect, album) {
                CardAction::None => {}
                action => chosen = Some((action, album.id.clone())),
            }
        }
        if let Some((action, id)) = chosen {
            self.card_action(action, id);
        }
    }

    /// Does what was asked of an album's card.
    pub(crate) fn card_action(&mut self, action: CardAction, album: String) {
        if action == CardAction::Play {
            self.play_from(&ListId::Album(album), 0);
        } else {
            self.open_as(action, Page::Album(album));
        }
    }

    /// Opens the page of a card that was clicked, here or in a tab behind this one.
    pub(crate) fn open_as(&mut self, action: CardAction, page: Page) {
        match action {
            CardAction::Open => self.open(page),
            CardAction::OpenBehind => self.open_tab(page, false),
            CardAction::None | CardAction::Play => {}
        }
    }

    /// A card of a grid: the cover, then the title and the artist (and year) aligned on the
    /// cover's left edge.
    fn album_card(&mut self, ui: &mut Ui, rect: Rect, album: &Album) -> CardAction {
        let palette = widgets::palette(ui);
        let id = Id::unique(("album-card", &album.id));
        let response = ui.interact(rect, id, Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &album.name));
        widgets::hand_on_hover(&response);
        let cover_rect = Rect::from_min_size(rect.min, Vec2::splat(rect.width()));
        let play = play_button(ui, cover_rect, id, &album.name);
        if !ui.is_rect_visible(rect) {
            return CardAction::None;
        }
        let cover = self.covers.get(&album.id, || album_cover_request(album));
        widgets::paint_cover(ui, cover_rect, cover, CARD_RADIUS);
        paint_card_hover(ui, cover_rect, response.hovered() || play.hovered(), &play);
        let painter = ui.painter();
        let text_top = cover_rect.bottom() + 10.0;
        let height = widgets::paint_line(
            painter,
            pos2(rect.left(), text_top),
            &album.name,
            font(Weight::Medium, 14.5),
            palette.text,
            rect.width(),
        );
        let subtitle = match album.year {
            Some(year) => format!("{} · {year}", album.artist),
            None => album.artist.clone(),
        };
        widgets::paint_line(
            painter,
            pos2(rect.left(), text_top + height + 2.0),
            &subtitle,
            font(Weight::Regular, 13.0),
            palette.weak_text,
            rect.width(),
        );
        CardAction::of(&response, &play)
    }

    fn album_page(&mut self, ui: &mut Ui, library: &Arc<LibraryView>, id: &str) {
        let Some(album) = library.album(id) else {
            empty_message(ui, "This album is no longer in the library.");
            return;
        };
        let list = ListId::Album(album.id.clone());
        let mut header = HeaderAction::default();
        let scrolled = scroll_page(ui, ("album-page", id), self.page_reach(), |ui| {
            header = self.album_header(ui, album);
            ui.add_space(30.0);
            // A hairline above the first row; each row draws the one under it.
            let palette = widgets::palette(ui);
            let width = ui.available_width();
            ui.spacing_mut().item_spacing.y = 0.0;
            let (line, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
            // Like the lines under the rows: inside the rows' fills.
            let (start, end) = layout::hairline_span(line.left(), line.right(), 0.0);
            ui.painter().hline(
                start..=end,
                line.center().y,
                Stroke::new(1.0, palette.separator),
            );
            for (index, track) in album.tracks.iter().enumerate() {
                let (rect, _) =
                    ui.allocate_exact_size(vec2(width, ALBUM_ROW_HEIGHT), Sense::hover());
                self.track_row(
                    ui,
                    rect,
                    &list,
                    index,
                    track,
                    RowKind::Album,
                    Some(album.artist.as_str()),
                );
            }
        });
        self.page_scroll_rect = Some(scrolled.inner_rect);
        if header.play {
            self.play_from(&list, 0);
        }
        if header.shuffle {
            self.play_shuffled(&list);
        }
        if header.artist {
            let artist = library
                .artist_named(&album.artist)
                .map(|artist| artist.id.clone());
            if let Some(artist) = artist {
                self.open(Page::Artist(artist));
            }
        }
    }

    /// The header of an album page: the cover, and beside it (under it in a narrow window) the
    /// title, the artist, the genre and year, the number of tracks and the length, and the
    /// Play and Shuffle buttons, centred on the cover.
    fn album_header(&mut self, ui: &mut Ui, album: &Album) -> HeaderAction {
        let palette = widgets::palette(ui);
        let width = ui.available_width();
        let header = layout::album_header(width);
        let text_width = header.text_width;
        let painter = ui.painter().clone();

        let title = wrapped(
            &painter,
            &album.name,
            font(Weight::Display, header.title),
            palette.text,
            text_width,
            3,
            -0.5,
        );
        let artist = wrapped(
            &painter,
            &album.artist,
            font(Weight::Regular, header.title),
            palette.accent_text,
            text_width,
            2,
            -0.3,
        );
        let genre = genre_and_year(album).map(|text| {
            let galley = widgets::one_line(
                &painter,
                &text,
                font(Weight::Bold, 13.0),
                palette.text,
                text_width,
            );
            (text, galley)
        });
        let mut details = vec![count(album.track_count, "track", "tracks")];
        if album.duration_ms > 0 {
            details.push(format_total(album.duration_ms));
        }
        let details = details.join(" · ");
        let details_galley = widgets::one_line(
            &painter,
            &details,
            font(Weight::Regular, 13.0),
            palette.weak_text,
            text_width,
        );
        let buttons_height = 40.0;
        let text_height = title.size().y
            + 2.0
            + artist.size().y
            + 14.0
            + genre
                .as_ref()
                .map_or(0.0, |(_, galley)| galley.size().y + 4.0)
            + details_galley.size().y
            + 22.0
            + buttons_height;
        let (height, cover_top, text_top, text_left) = if header.stacked {
            (
                header.cover + 26.0 + text_height,
                0.0,
                header.cover + 26.0,
                0.0,
            )
        } else {
            // The cover at the top (nothing above it on the page), the text centred beside it.
            let height = header.cover.max(text_height);
            (
                height,
                0.0,
                (height - text_height) / 2.0,
                header.cover + layout::ALBUM_HEADER_GAP,
            )
        };
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let cover_rect =
            Rect::from_min_size(rect.min + vec2(0.0, cover_top), Vec2::splat(header.cover));
        self.detail_picture = Some(cover_rect);
        let cover = self.covers.get(&album.id, || album_cover_request(album));
        widgets::paint_cover(ui, cover_rect, cover, CARD_RADIUS);

        let left = rect.left() + text_left;
        let mut y = rect.top() + text_top;
        let id = Id::unique(("album-header", &album.id));
        let title_rect = Rect::from_min_size(pos2(left, y), title.size());
        text_node(ui, title_rect, id.with("title"), &album.name);
        painter.galley(title_rect.min, title, palette.text);
        y = title_rect.bottom() + 2.0;

        // The artist opens the artist's page.
        let artist_rect = Rect::from_min_size(pos2(left, y), artist.size());
        let link = ui.interact(artist_rect, id.with("artist"), Sense::click());
        link.widget_info(|| WidgetInfo::labeled(Role::Link, true, &album.artist));
        let link = link.on_hover_cursor(egui::CursorIcon::PointingHand);
        if link.hovered() {
            for row in &artist.rows {
                let row_rect = row.rect().translate(artist_rect.min.to_vec2());
                painter.hline(
                    row_rect.x_range(),
                    row_rect.bottom() - 2.0,
                    Stroke::new(1.5, palette.accent_text),
                );
            }
        }
        painter.galley(artist_rect.min, artist, palette.accent_text);
        y = artist_rect.bottom() + 14.0;

        if let Some((text, galley)) = genre {
            let genre_rect = Rect::from_min_size(pos2(left, y), galley.size());
            text_node(ui, genre_rect, id.with("genre"), &text);
            painter.galley(genre_rect.min, galley, palette.text);
            y = genre_rect.bottom() + 4.0;
        }
        let details_rect = Rect::from_min_size(pos2(left, y), details_galley.size());
        text_node(ui, details_rect, id.with("details"), &details);
        painter.galley(details_rect.min, details_galley, palette.weak_text);
        y = details_rect.bottom() + 22.0;

        let mut action = HeaderAction {
            artist: link.clicked(),
            ..HeaderAction::default()
        };
        let buttons = Rect::from_min_size(pos2(left, y), vec2(text_width, buttons_height));
        // A child that does not move the page's cursor (the header's rect is allocated).
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(buttons)
                .layout(Layout::left_to_right(Align::Center)),
        );
        child.spacing_mut().item_spacing.x = 12.0;
        action.play =
            widgets::pill_button(&mut child, Some(Icon::Play), "Play", "Play album", true)
                .clicked();
        action.shuffle = widgets::pill_button(
            &mut child,
            Some(Icon::Shuffle),
            "Shuffle",
            "Shuffle album",
            false,
        )
        .clicked();
        action
    }

    // ----- Tracks -----

    /// Draws a track row in `rect` and handles its clicks, its "more" button and its menu.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn track_row(
        &mut self,
        ui: &Ui,
        rect: Rect,
        list: &ListId,
        index: usize,
        track: &Arc<Track>,
        kind: RowKind,
        album_artist: Option<&str>,
    ) {
        let palette = widgets::palette(ui);
        let id = Id::unique(("track-row", list_tag(list), index));
        let selected = self.is_selected(list, index);
        let response = row_at(ui, rect, id, &track.title, selected);
        let playable = formats::is_playable(&track.format);
        let response = if playable {
            response
        } else {
            response.on_hover_text(formats::unplayable_hint(&track.format))
        };

        // The "more" button, at the right end, over the row.
        let more_rect = Rect::from_center_size(
            pos2(rect.right() - 22.0, rect.center().y),
            Vec2::splat(28.0),
        );
        let more = ui.interact(more_rect, id.with("more"), Sense::click());
        let more_label = format!("More options for {}", track.title);
        more.widget_info(|| WidgetInfo::labeled(Role::Button, true, &more_label));
        widgets::hand_on_hover(&more);
        let more = more.on_hover_text("More");

        // Its menu, also opened by a right click on the row.
        let library = self.library.clone();
        let album_id = library
            .as_ref()
            .and_then(|library| library.album_of(track))
            .map(|album| album.id.clone());
        let artist_id = library
            .as_ref()
            .and_then(|library| library.artist_named(track_artist(track)))
            .map(|artist| artist.id.clone());
        let menu = |ui: &mut Ui| track_menu(ui, album_id.as_deref(), artist_id.as_deref());
        let mut action =
            widgets::glass_menu(Popup::menu(&more), menu).and_then(|shown| shown.inner);
        if let Some(shown) = widgets::glass_menu(Popup::context_menu(&response), menu) {
            action = action.or(shown.inner);
        }
        let menu_open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&more))
            || Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));

        if response.double_clicked() {
            self.play_from(list, index);
        } else if response.clicked() || response.secondary_clicked() {
            self.select(list, index);
        }
        if let Some(action) = action {
            self.track_action(list, index, track, action);
        }
        if !ui.is_rect_visible(rect) {
            return;
        }
        let current = self
            .playback
            .current()
            .is_some_and(|playing| playing.path == track.path);
        let (title_colour, other_colour) = if !playable {
            (palette.faint_text, palette.faint_text)
        } else if current {
            (palette.accent_text, palette.weak_text)
        } else {
            (palette.text, palette.weak_text)
        };
        let hovered = response.hovered() || more.hovered();
        let painter = ui.painter();
        // The row keeps its hover fill while the pointer is on its button or its menu is open.
        if !selected && !response.hovered() && (more.hovered() || menu_open) {
            painter.rect_filled(rect, CornerRadius::same(ROW_RADIUS), palette.hover);
        }

        // Hairlines start where the text starts (after the number or the cover).
        let cover_rect = Rect::from_min_size(
            pos2(rect.left() + 4.0, rect.center().y - 22.0),
            Vec2::splat(44.0),
        );
        // In an album, from the number column to the right end, as the one above the list.
        let (hairline_inset, hairline) = match kind {
            RowKind::Album => (0.0, true),
            RowKind::Table | RowKind::Simple => (14.0, true),
            RowKind::Compact { hairline } => (cover_rect.right() + 12.0 - rect.left(), hairline),
        };
        if hairline && !hovered && !selected && !menu_open {
            widgets::row_hairline(painter, rect, hairline_inset, &palette);
        }

        // The "more" button is always shown; brighter under the pointer or on its row.
        if more.hovered() || menu_open {
            painter.circle_filled(more_rect.center(), 14.0, palette.hover);
        }
        let colour = if more.hovered() || hovered || selected || menu_open {
            palette.text
        } else {
            palette.weak_text
        };
        widgets::paint_icon(
            painter,
            Rect::from_center_size(more_rect.center(), Vec2::splat(18.0)),
            Icon::More,
            colour,
        );

        let body = font(Weight::Regular, 14.5);
        let small = font(Weight::Regular, 13.0);
        let duration_right = match kind {
            // In the table, the duration column (as in the header).
            RowKind::Table => {
                let [_, _, _, (_, end)] = table_columns(rect.width() - MORE_WIDTH);
                rect.left() + end
            }
            _ => rect.right() - MORE_WIDTH - 4.0,
        };
        if !matches!(kind, RowKind::Compact { .. }) {
            let duration = track.duration_ms.map(format_duration).unwrap_or_default();
            painter.text(
                pos2(duration_right, rect.center().y),
                Align2::RIGHT_CENTER,
                duration,
                small.clone(),
                other_colour,
            );
        }
        let text_right = duration_right - 64.0;
        match kind {
            RowKind::Album => {
                let number_rect = Rect::from_center_size(
                    pos2(rect.left() + NUMBER_COLUMN / 2.0, rect.center().y),
                    Vec2::splat(14.0),
                );
                if current {
                    let icon = if self.playback.is_playing() {
                        Icon::Volume
                    } else {
                        Icon::Pause
                    };
                    widgets::paint_icon(painter, number_rect, icon, palette.accent_text);
                } else {
                    let number = track
                        .track_number
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    painter.text(
                        number_rect.center(),
                        Align2::CENTER_CENTER,
                        number,
                        small.clone(),
                        palette.weak_text,
                    );
                }
                let left = rect.left() + NUMBER_COLUMN;
                let artist = track
                    .artist
                    .as_deref()
                    .filter(|artist| Some(*artist) != album_artist);
                match artist {
                    Some(artist) => {
                        let y = rect.top() + 7.0;
                        let h = widgets::paint_line(
                            painter,
                            pos2(left, y),
                            &track.title,
                            body,
                            title_colour,
                            text_right - left,
                        );
                        widgets::paint_line(
                            painter,
                            pos2(left, y + h),
                            artist,
                            small,
                            other_colour,
                            text_right - left,
                        );
                    }
                    None => {
                        let galley = widgets::one_line(
                            painter,
                            &track.title,
                            body,
                            title_colour,
                            text_right - left,
                        );
                        let y = rect.center().y - galley.size().y / 2.0;
                        painter.galley(pos2(left, y), galley, title_colour);
                    }
                }
            }
            RowKind::Table => {
                let columns = table_columns(rect.width() - MORE_WIDTH);
                let texts = [
                    (track.title.as_str(), title_colour),
                    (track_artist(track), other_colour),
                    (track.album.as_deref().unwrap_or(""), other_colour),
                ];
                for ((text, colour), (from, to)) in texts.into_iter().zip(columns) {
                    let galley = widgets::one_line(painter, text, body.clone(), colour, to - from);
                    let y = rect.center().y - galley.size().y / 2.0;
                    painter.galley(pos2(rect.left() + from, y), galley, colour);
                }
            }
            RowKind::Simple => {
                let left = rect.left() + 14.0;
                let y = rect.top() + 8.0;
                let h = widgets::paint_line(
                    painter,
                    pos2(left, y),
                    &track.title,
                    body,
                    title_colour,
                    text_right - left,
                );
                let mut subtitle = track_artist(track).to_owned();
                if let Some(album) = &track.album {
                    if !subtitle.is_empty() {
                        subtitle.push_str(" · ");
                    }
                    subtitle.push_str(album);
                }
                widgets::paint_line(
                    painter,
                    pos2(left, y + h + 2.0),
                    &subtitle,
                    small,
                    other_colour,
                    text_right - left,
                );
            }
            RowKind::Compact { .. } => {
                let cover = self.track_cover(track);
                widgets::paint_cover(ui, cover_rect, cover, THUMB_RADIUS);
                let painter = ui.painter();
                let left = cover_rect.right() + 12.0;
                let width = (rect.right() - MORE_WIDTH - left).max(20.0);
                let y = rect.center().y - 18.0;
                let h = widgets::paint_line(
                    painter,
                    pos2(left, y),
                    &track.title,
                    font(Weight::Regular, 14.0),
                    title_colour,
                    width,
                );
                widgets::paint_line(
                    painter,
                    pos2(left, y + h + 1.0),
                    track_artist(track),
                    font(Weight::Regular, 12.5),
                    other_colour,
                    width,
                );
            }
        }
    }

    /// Does what a track's "more" menu asked for.
    fn track_action(
        &mut self,
        list: &ListId,
        index: usize,
        track: &Arc<Track>,
        action: TrackAction,
    ) {
        match action {
            TrackAction::Play => self.play_from(list, index),
            TrackAction::PlayNext => self.play_next(Arc::clone(track)),
            TrackAction::AddToQueue => self.add_to_queue(Arc::clone(track)),
            TrackAction::GoToAlbum(id) => self.open(Page::Album(id)),
            TrackAction::GoToArtist(id) => self.open(Page::Artist(id)),
            TrackAction::ShowFile => {
                if let Err(message) = flacora::runner::reveal(Path::new(&track.path)) {
                    self.notify(message);
                }
            }
        }
    }

    fn tracks_page(&mut self, ui: &mut Ui, library: &Arc<LibraryView>) {
        let palette = widgets::palette(ui);
        let tracks = library.tracks();
        if tracks.is_empty() {
            empty_message(ui, "No tracks yet.");
            return;
        }
        // The header: a click on a column sorts by it, a second click reverses.
        let width = ui.available_width();
        let (header, _) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
        let columns = table_columns(width - MORE_WIDTH);
        for (column, (from, to)) in TrackColumn::ALL.into_iter().zip(columns) {
            let rect = Rect::from_x_y_ranges(
                header.left() + from - 6.0..=header.left() + to + 6.0,
                header.y_range(),
            );
            let label = format!("Sort by {}", column.label().to_lowercase());
            let response = ui.interact(rect, Id::unique(("sort", column.label())), Sense::click());
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
            widgets::hand_on_hover(&response);
            let active = self.track_sort.column == column;
            let colour = if active || response.hovered() {
                palette.text
            } else {
                palette.weak_text
            };
            let painter = ui.painter();
            let (anchor, x) = if column == TrackColumn::Duration {
                (Align2::RIGHT_CENTER, header.left() + to)
            } else {
                (Align2::LEFT_CENTER, header.left() + from)
            };
            let galley = painter.layout_no_wrap(
                column.label().to_owned(),
                font(Weight::Semibold, 12.0),
                colour,
            );
            let text_rect = anchor.anchor_size(pos2(x, header.center().y), galley.size());
            painter.galley(text_rect.min, galley, colour);
            if active {
                let arrow_x = if column == TrackColumn::Duration {
                    text_rect.left() - 12.0
                } else {
                    text_rect.right() + 6.0
                };
                let arrow =
                    Rect::from_min_size(pos2(arrow_x, header.center().y - 3.5), vec2(7.0, 7.0));
                let points = if self.track_sort.ascending {
                    vec![
                        arrow.center_top(),
                        arrow.right_bottom(),
                        arrow.left_bottom(),
                    ]
                } else {
                    vec![arrow.left_top(), arrow.right_top(), arrow.center_bottom()]
                };
                painter.add(egui::Shape::convex_polygon(
                    points,
                    palette.accent_text,
                    Stroke::NONE,
                ));
            }
            if response.clicked() {
                self.track_sort = self.track_sort.clicked(column);
            }
        }
        // Like the lines under the rows: inside the rows' fills.
        let (start, end) = layout::hairline_span(header.left(), header.right(), 0.0);
        ui.painter().hline(
            start..=end,
            header.bottom() - 0.5,
            Stroke::new(1.0, palette.separator),
        );
        ui.add_space(2.0);

        let order = self.sorted_tracks();
        let list = ListId::AllTracks;
        let scrolled = scroll_page(ui, "tracks-table", self.page_reach(), |ui| {
            let size = vec2(ui.available_width(), ROW_HEIGHT * order.len() as f32);
            let (area, _) = ui.allocate_exact_size(size, Sense::hover());
            let view = ui.clip_rect().translate(-area.min.to_vec2());
            for position in visible_rows(view.top(), view.bottom(), ROW_HEIGHT, order.len()) {
                let Some(track) = order.get(position).and_then(|&index| tracks.get(index)) else {
                    continue;
                };
                let rect = Rect::from_min_size(
                    area.min + vec2(0.0, position as f32 * ROW_HEIGHT),
                    vec2(area.width(), ROW_HEIGHT),
                );
                self.track_row(ui, rect, &list, position, track, RowKind::Table, None);
            }
        });
        self.page_scroll_rect = Some(scrolled.inner_rect);
    }

    // ----- Artists -----

    fn artists_page(&mut self, ui: &mut Ui, library: &Arc<LibraryView>) {
        let artists = &library.loaded.library.artists;
        let mut open = None;
        let scrolled = scroll_page(ui, "artists-grid", self.page_reach(), |ui| {
            self.page_head(ui);
            if artists.is_empty() {
                empty_message(
                    ui,
                    "No artists yet. Artists appear when your files carry artist tags.",
                );
                return;
            }
            let grid = Grid::with_cells(ui.available_width(), artists.len(), 170.0, 130.0);
            for (index, rect) in grid.show(ui) {
                let Some(artist) = artists.get(index) else {
                    continue;
                };
                let response = self.artist_card(ui, rect, library, artist);
                match CardAction::of_click(&response) {
                    CardAction::None => {}
                    action => open = Some((action, artist.id.clone())),
                }
            }
        });
        self.page_scroll_rect = Some(scrolled.inner_rect);
        if let Some((action, id)) = open {
            self.open_as(action, Page::Artist(id));
        }
    }

    /// A cell of the artists grid: the round picture, the name and the numbers centred under
    /// it.
    fn artist_card(
        &mut self,
        ui: &Ui,
        rect: Rect,
        library: &LibraryView,
        artist: &Artist,
    ) -> Response {
        let response = ui.interact(
            rect,
            Id::unique(("artist-card", &artist.id)),
            Sense::click(),
        );
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &artist.name));
        widgets::hand_on_hover(&response);
        if ui.is_rect_visible(rect) {
            let picture = Rect::from_min_size(rect.min, Vec2::splat(rect.width()));
            self.paint_artist_picture(
                ui,
                picture,
                &artist.name,
                library.artist_picture(&artist.id).map(Arc::as_ref),
            );
            if response.hovered() {
                ui.painter().circle_filled(
                    picture.center(),
                    picture.width() / 2.0,
                    Color32::from_black_alpha(40),
                );
            }
            let tracks = artist
                .track_count
                .max(artist.albums.iter().map(|album| album.track_count).sum());
            let detail = format!(
                "{} · {}",
                count(artist.album_count, "album", "albums"),
                count(tracks, "track", "tracks")
            );
            paint_centred_name(ui, picture, &artist.name, Some(&detail));
        }
        response
    }

    fn artist_row(
        &mut self,
        ui: &Ui,
        rect: Rect,
        library: &LibraryView,
        artist: &Artist,
    ) -> Response {
        let palette = widgets::palette(ui);
        let response = row_at(
            ui,
            rect,
            Id::unique(("artist-row", &artist.id)),
            &artist.name,
            false,
        );
        // One click opens the artist (unlike a track row, where one click only selects).
        widgets::hand_on_hover(&response);
        if ui.is_rect_visible(rect) {
            let picture = Rect::from_center_size(
                pos2(rect.left() + 30.0, rect.center().y),
                Vec2::splat(40.0),
            );
            let left = picture.right() + 14.0;
            if !response.hovered() {
                widgets::row_hairline(ui.painter(), rect, left - rect.left(), &palette);
            }
            self.paint_artist_picture(
                ui,
                picture,
                &artist.name,
                library.artist_picture(&artist.id).map(Arc::as_ref),
            );
            let painter = ui.painter();
            let width = rect.right() - left - 12.0;
            let h = widgets::paint_line(
                painter,
                pos2(left, rect.top() + 9.0),
                &artist.name,
                font(Weight::Medium, 14.5),
                palette.text,
                width,
            );
            let tracks = artist
                .track_count
                .max(artist.albums.iter().map(|album| album.track_count).sum());
            let detail = format!(
                "{} · {}",
                count(artist.album_count, "album", "albums"),
                count(tracks, "track", "tracks")
            );
            widgets::paint_line(
                painter,
                pos2(left, rect.top() + 11.0 + h),
                &detail,
                font(Weight::Regular, 13.0),
                palette.weak_text,
                width,
            );
        }
        response
    }

    fn artist_page(&mut self, ui: &mut Ui, library: &Arc<LibraryView>, id: &str) {
        let palette = widgets::palette(ui);
        let Some(artist) = library.artist(id) else {
            empty_message(ui, "This artist is no longer in the library.");
            return;
        };
        let mut play = false;
        let scrolled = scroll_page(ui, ("artist-page", id), self.page_reach(), |ui| {
            ui.horizontal_top(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(168.0), Sense::hover());
                self.detail_picture = Some(rect);
                self.paint_artist_picture(
                    ui,
                    rect,
                    &artist.name,
                    library.artist_picture(&artist.id).map(Arc::as_ref),
                );
                ui.add_space(26.0);
                ui.vertical(|ui| {
                    ui.add_space(34.0);
                    widgets::caption(ui, "Artist");
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(formats::visual_order(&artist.name))
                                .font(font(Weight::Display, 34.0))
                                .extra_letter_spacing(-0.5),
                        )
                        .wrap(),
                    );
                    let tracks = artist
                        .albums
                        .iter()
                        .map(|album| album.track_count)
                        .sum::<usize>()
                        + artist.loose_tracks.len();
                    ui.label(
                        RichText::new(format!(
                            "{} · {}",
                            count(artist.album_count, "album", "albums"),
                            count(tracks, "track", "tracks")
                        ))
                        .size(13.0)
                        .color(palette.weak_text),
                    );
                    ui.add_space(14.0);
                    if widgets::pill_button(ui, Some(Icon::Play), "Play", "Play all", true)
                        .clicked()
                    {
                        play = true;
                    }
                });
            });
            if !artist.albums.is_empty() {
                ui.add_space(30.0);
                section_title(ui, "Albums");
                let albums: Vec<&Album> = artist.albums.iter().map(Arc::as_ref).collect();
                self.album_cards(ui, &albums);
            }
            if !artist.loose_tracks.is_empty() {
                ui.add_space(30.0);
                section_title(ui, "Tracks without an album");
                let list = ListId::ArtistLoose(artist.id.clone());
                for (index, track) in artist.loose_tracks.iter().enumerate() {
                    let width = ui.available_width();
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(width, TALL_ROW_HEIGHT), Sense::hover());
                    self.track_row(ui, rect, &list, index, track, RowKind::Simple, None);
                }
            }
        });
        self.page_scroll_rect = Some(scrolled.inner_rect);
        if play {
            self.play_from(&ListId::Artist(artist.id.clone()), 0);
        }
    }

    // ----- Search -----

    /// The search page: what the text in the sidebar's field finds, as you type.
    fn search_page(&mut self, ui: &mut Ui, library: &Arc<LibraryView>) {
        let palette = widgets::palette(ui);
        let result = self.search_result();
        let mut open = None;
        let scrolled = scroll_page(ui, "search-results", self.page_reach(), |ui| {
            self.page_head(ui);
            let say = |ui: &mut Ui, text: String| {
                ui.label(RichText::new(text).size(15.0).color(palette.weak_text));
            };
            let Some(result) = &result else {
                say(
                    ui,
                    "Type the name of an artist, an album or a track.".to_owned(),
                );
                return;
            };
            if result.tracks.is_empty() && result.albums.is_empty() && result.artists.is_empty() {
                say(ui, format!("Nothing matches “{}”.", self.search.trim()));
                return;
            }
            if !result.artists.is_empty() {
                section_title(ui, &format!("Artists ({})", result.artists.len()));
                for artist in result.artists.iter().take(SEARCH_ARTISTS) {
                    let width = ui.available_width();
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(width, TALL_ROW_HEIGHT), Sense::hover());
                    let response = self.artist_row(ui, rect, library, artist);
                    match CardAction::of_click(&response) {
                        CardAction::None => {}
                        action => open = Some((action, artist.id.clone())),
                    }
                }
                ui.add_space(26.0);
            }
            if !result.albums.is_empty() {
                section_title(ui, &format!("Albums ({})", result.albums.len()));
                // The albums of the library, so that their covers are shared with the grid.
                let albums: Vec<&Album> = result
                    .albums
                    .iter()
                    .take(SEARCH_ALBUMS)
                    .filter_map(|album| library.album(&album.id).map(Arc::as_ref))
                    .collect();
                self.album_cards(ui, &albums);
                ui.add_space(26.0);
            }
            if !result.tracks.is_empty() {
                section_title(ui, &format!("Tracks ({})", result.tracks.len()));
                for (index, track) in result.tracks.iter().take(SEARCH_TRACKS).enumerate() {
                    let width = ui.available_width();
                    let (rect, _) =
                        ui.allocate_exact_size(vec2(width, TALL_ROW_HEIGHT), Sense::hover());
                    self.track_row(
                        ui,
                        rect,
                        &ListId::Search,
                        index,
                        track,
                        RowKind::Simple,
                        None,
                    );
                }
                if result.tracks.len() > SEARCH_TRACKS {
                    ui.label(
                        RichText::new(format!(
                            "Showing the first {SEARCH_TRACKS} of {} tracks.",
                            group_thousands(result.tracks.len())
                        ))
                        .color(palette.weak_text),
                    );
                }
            }
        });
        self.page_scroll_rect = Some(scrolled.inner_rect);
        if let Some((action, id)) = open {
            self.open_as(action, Page::Artist(id));
        }
    }

    // ----- Settings -----

    fn settings_page(&mut self, ui: &mut Ui, library: &Arc<LibraryView>) {
        let palette = widgets::palette(ui);
        let mut change_folder = false;
        let mut rescan = false;
        let mut online = self.settings.online;
        let mut auto_scan = self.settings.auto_scan;
        let watch_problem = self.watch_problem();
        let fallback_every = self.scan_timing.fallback_every;
        let mut theme = self.settings.theme;
        let mut solid = self.settings.reduce_transparency;
        let mut clear_plays = false;
        let mut show_skipped = false;
        let mut show_licences = false;
        let mut auto_update = self.settings.auto_update;
        let mut check_update = false;
        let mut restart = false;
        let mut open_releases = false;
        let mut discord = self.settings.discord_presence;
        let discord_status = self.discord_status();
        let scrolled = scroll_page(ui, "settings", self.page_reach(), |ui| {
            self.page_head(ui);
            ui.set_max_width(680.0);
            ui.add_space(6.0);
            settings_group(ui, &palette, "Music folder", |ui| {
                let folder = self.settings.music_folder.as_ref().map_or_else(
                    || "None chosen".to_owned(),
                    |path| path.display().to_string(),
                );
                ui.label(RichText::new(folder).font(font(Weight::Medium, 14.5)));
                let lib = &library.loaded.library;
                ui.label(
                    RichText::new(format!(
                        "{} in {} by {}",
                        count(lib.tracks.len(), "track", "tracks"),
                        count(lib.albums.len(), "album", "albums"),
                        count(lib.artists.len(), "artist", "artists")
                    ))
                    .size(13.0)
                    .color(palette.weak_text),
                );
                let skipped = library.loaded.skipped.len();
                if skipped > 0 {
                    group_hairline(ui, &palette);
                    if ui
                        .add(egui::Link::new(
                            RichText::new(count(
                                skipped,
                                "file could not be read",
                                "files could not be read",
                            ))
                            .color(palette.accent_text),
                        ))
                        .clicked()
                    {
                        show_skipped = true;
                    }
                }
                group_hairline(ui, &palette);
                ui.horizontal(|ui| {
                    if ui.button("Change folder…").clicked() {
                        change_folder = true;
                    }
                    ui.add_enabled_ui(self.loader.is_none(), |ui| {
                        if ui.button("Rescan").clicked() {
                            rescan = true;
                        }
                    });
                });
                group_hairline(ui, &palette);
                widgets::switch(ui, &mut auto_scan, "Scan automatically when files change");
                let note = match (&watch_problem, auto_scan) {
                    (Some(problem), true) => problem.explanation(fallback_every),
                    (None, true) => "Added, changed and removed files show up a few seconds \
                                     after the changes stop."
                        .to_owned(),
                    (_, false) => "Changes show after Rescan or the next start.".to_owned(),
                };
                let colour = if watch_problem.is_some() && auto_scan {
                    palette.warning
                } else {
                    palette.weak_text
                };
                ui.add(egui::Label::new(RichText::new(note).size(13.0).color(colour)).wrap());
            });
            settings_group(ui, &palette, "Online extras", |ui| {
                widgets::switch(ui, &mut online, "Find missing album covers online");
                group_hairline(ui, &palette);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "When an album has no cover of its own, RustMusic sends its artist and title to \
                             MusicBrainz (musicbrainz.org) to identify it, and downloads the cover from the \
                             Cover Art Archive (coverartarchive.org). Covers found are kept on this computer. \
                             Nothing else is sent, and no account or key is needed.",
                        )
                        .size(13.0)
                        .color(palette.weak_text),
                    )
                    .wrap(),
                );
            });
            settings_group(ui, &palette, "Updates", |ui| {
                widgets::switch(ui, &mut auto_update, "Update automatically");
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "A few seconds after it starts, and every few hours after that, \
                             RustMusic asks GitHub for a new version and installs it for the \
                             next start.",
                        )
                        .size(13.0)
                        .color(palette.weak_text),
                    )
                    .wrap(),
                );
                group_hairline(ui, &palette);
                let status = self.updates.status();
                let trouble = matches!(
                    status,
                    UpdateStatus::Done(
                        Outcome::Available { .. }
                            | Outcome::Failed { .. }
                            | Outcome::CouldNotCheck { .. }
                    )
                );
                let colour = if trouble {
                    palette.warning
                } else {
                    palette.text
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(status.text())
                            .font(font(Weight::Medium, 14.5))
                            .color(colour),
                    )
                    .wrap(),
                );
                let installed = self.updates.restart_pending();
                let offer_page = matches!(
                    status,
                    UpdateStatus::Done(Outcome::Available { .. } | Outcome::Failed { .. })
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(self.updates.can_check(), |ui| {
                        if ui.button("Check now").clicked() {
                            check_update = true;
                        }
                    });
                    if installed && widgets::accent_button(ui, "Restart now").clicked() {
                        restart = true;
                    }
                    if offer_page && ui.button("Open the releases page").clicked() {
                        open_releases = true;
                    }
                });
            });
            settings_group(ui, &palette, "Discord", |ui| {
                widgets::switch(ui, &mut discord, "Show what I'm listening to on Discord");
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "While Discord runs on this computer, your Discord profile shows \
                         the track, the artist, the album's cover and how far it has \
                         played, to the people who can see your activity. With \
                         \"Find missing album covers online\" on, the cover is looked up \
                         through MusicBrainz in the Cover Art Archive; an album the archive \
                         does not have shows the RustMusic logo.",
                        )
                        .size(13.0)
                        .color(palette.weak_text),
                    )
                    .wrap(),
                );
                group_hairline(ui, &palette);
                ui.add(
                    egui::Label::new(
                        RichText::new(discord_status.text())
                            .font(font(Weight::Medium, 14.5))
                            .color(palette.text),
                    )
                    .wrap(),
                );
            });
            settings_group(ui, &palette, "Appearance", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Theme");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(chosen) = widgets::segmented(
                            ui,
                            &[(Theme::Light, "Light"), (Theme::Dark, "Dark")],
                            theme,
                        ) {
                            theme = chosen;
                        }
                    });
                });
                group_hairline(ui, &palette);
                widgets::switch(ui, &mut solid, "Reduce transparency");
                ui.add(egui::Label::new(RichText::new(
    "Paints solid panes instead of glass, which is lighter work for the graphics card.",
).size(13.0).color(palette.weak_text)).wrap());
            });
            settings_group(ui, &palette, "Play history", |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "What you listen to for at least 30 seconds is counted for \
                                     Recently Played and Most Played on the home page. The counts \
                                     stay on this computer.",
                        )
                        .size(13.0)
                        .color(palette.weak_text),
                    )
                    .wrap(),
                );
                ui.add_space(4.0);
                ui.add_enabled_ui(!self.plays.is_empty(), |ui| {
                    clear_plays = ui.button("Clear play history").clicked();
                });
            });
            settings_group(ui, &palette, "About", |ui| {
                ui.label(
                    RichText::new(format!("RustMusic {}", env!("CARGO_PKG_VERSION")))
                        .font(font(Weight::Semibold, 14.5)),
                );
                ui.hyperlink_to(
                    "github.com/LilVoxa/RustMusic",
                    "https://github.com/LilVoxa/RustMusic",
                );
                for text in [
                    "Album information and covers found online come from MusicBrainz and the Cover \
                     Art Archive.",
                    "Plays MP3, FLAC, WAV, AIFF, Ogg Vorbis, AAC and ALAC. Opus, Speex, WavPack, \
                     Monkey's Audio and Musepack files are listed but cannot be played.",
                    "Interface font: Inter, by the Inter Project Authors, under the SIL Open Font \
                     License 1.1.",
                ] {
                    group_hairline(ui, &palette);
                    ui.add(
                        egui::Label::new(RichText::new(text).size(13.0).color(palette.weak_text))
                            .wrap(),
                    );
                }
                group_hairline(ui, &palette);
                if ui
                    .add(egui::Link::new(
                        RichText::new("Licences").color(palette.accent_text),
                    ))
                    .clicked()
                {
                    show_licences = true;
                }
            });
        });
        self.page_scroll_rect = Some(scrolled.inner_rect);
        if online != self.settings.online {
            self.set_online(online);
        }
        if auto_scan != self.settings.auto_scan {
            self.set_auto_scan(auto_scan);
        }
        if theme != self.settings.theme {
            self.set_theme(theme);
        }
        if change_folder {
            self.choose_folder();
        }
        if rescan {
            self.rescan();
        }
        if show_skipped {
            self.show_skipped = true;
        }
        if show_licences {
            self.show_licences = true;
        }
        if auto_update != self.settings.auto_update {
            self.set_auto_update(auto_update);
        }
        if check_update {
            self.check_for_update();
        }
        if restart {
            self.restart_now();
        }
        if open_releases {
            ui.ctx().open_url(egui::OpenUrl::new_tab(RELEASES_PAGE));
        }
        if discord != self.settings.discord_presence {
            self.set_discord_presence(discord);
        }
        if solid != self.settings.reduce_transparency {
            self.set_reduce_transparency(solid);
        }
        if clear_plays {
            self.plays.clear();
        }
    }

    // ----- Windows over the page -----

    pub(crate) fn skipped_window(&mut self, ctx: &egui::Context) {
        if !self.show_skipped {
            return;
        }
        let Some(library) = self.library.clone() else {
            self.show_skipped = false;
            return;
        };
        let shown = widgets::dialog(
            ctx,
            "Files that could not be read",
            "Close the list",
            vec2(620.0, 420.0),
            |ui| {
                let palette = widgets::palette(ui);
                ui.label(
                    RichText::new(
                        "These files have an audio extension but could not be read. They are left \
                         out of the library.",
                    )
                    .size(13.0)
                    .color(palette.weak_text),
                );
                ui.add_space(8.0);
                ScrollArea::vertical()
                    .id_salt("skipped")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for skipped in &library.loaded.skipped {
                            ui.label(RichText::new(&skipped.path).font(font(Weight::Medium, 13.5)));
                            ui.label(
                                RichText::new(&skipped.reason)
                                    .size(12.0)
                                    .color(palette.weak_text),
                            );
                            group_hairline(ui, &palette);
                        }
                    });
            },
        );
        self.show_skipped = shown.is_some();
    }

    /// The licences of RustMusic and of its font (from Licences in the settings' About group):
    /// a modal window of a fixed size in the middle of the player's window (`window`), about
    /// 640 points wide and 70% of the window's height, whose text scrolls inside. Its cross,
    /// Escape and a click outside it close it.
    pub(crate) fn licences_window(&mut self, ctx: &egui::Context, window: Rect) {
        if !self.show_licences {
            self.licences_rect = None;
            return;
        }
        let size = vec2(
            LICENCES_WIDTH.min(window.width() - 48.0),
            (window.height() * LICENCES_HEIGHT_SHARE).round(),
        );
        self.licences_rect = widgets::dialog(ctx, "Licences", "Close the licences", size, |ui| {
            let palette = widgets::palette(ui);
            ScrollArea::vertical()
                .id_salt("licences")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (index, (heading, text)) in licences::ALL.into_iter().enumerate() {
                        if index > 0 {
                            group_hairline(ui, &palette);
                        }
                        ui.label(RichText::new(heading).font(font(Weight::Semibold, 14.5)));
                        ui.add_space(4.0);
                        let text = RichText::new(text.trim_end());
                        let text = text.size(12.5).color(palette.weak_text);
                        ui.add(egui::Label::new(text).wrap());
                        ui.add_space(6.0);
                    }
                });
        });
        self.show_licences = self.licences_rect.is_some();
    }

    /// The notice that a new version is installed, with Restart now and Later, just above the
    /// floating player (it never covers the playback controls). Returns the height it takes.
    fn update_notice(&mut self, ctx: &egui::Context) -> f32 {
        let Some(notice) = self.updates.notice() else {
            return 0.0;
        };
        let (text, button) = match &notice {
            UpdateNotice::Restart(text) => (text.as_str(), "Restart now"),
            UpdateNotice::Available(text) => (text.as_str(), "Open the releases page"),
        };
        let palette = Palette::of(self.settings.theme);
        let mut pressed = false;
        let mut later = false;
        let shown = egui::Area::new(Id::unique("update-notice"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -PILL_SPACE - 14.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                notice_frame(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(text).size(13.5).color(palette.text));
                        ui.add_space(10.0);
                        if widgets::accent_button(ui, button).clicked() {
                            pressed = true;
                        }
                        if ui.button("Later").clicked() {
                            later = true;
                        }
                    });
                });
            });
        if pressed {
            match notice {
                UpdateNotice::Restart(_) => self.restart_now(),
                UpdateNotice::Available(_) => {
                    ctx.open_url(egui::OpenUrl::new_tab(RELEASES_PAGE));
                }
            }
        }
        if later {
            self.hide_update_notice();
        }
        shown.response.rect.height() + 8.0
    }

    pub(crate) fn notices_overlay(&mut self, ctx: &egui::Context) {
        let mut above = self.update_notice(ctx);
        let palette = Palette::of(self.settings.theme);
        // Flacora's own notices, with their buttons, while its page is the one shown.
        if matches!(self.page, Page::Flacora) {
            above += self.flacora.notices(ctx, &palette, above);
        }
        if self.notices.is_empty() {
            return;
        }
        egui::Area::new(Id::unique("notices"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -PILL_SPACE - 14.0 - above))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                for notice in &self.notices {
                    notice_frame(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&notice.text).size(13.5).color(palette.text),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(8.0);
                }
            });
    }
}

/// The glass of a notice.
pub(crate) fn notice_frame<R>(
    ui: &mut Ui,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    widgets::glass_frame(ui, PANEL_RADIUS, Margin::symmetric(18, 10), add_contents)
}

/// What was clicked in an album page's header.
#[derive(Debug, Clone, Copy, Default)]
struct HeaderAction {
    play: bool,
    shuffle: bool,
    /// The artist's name, which opens their page.
    artist: bool,
}

/// What was asked of a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardAction {
    None,
    Open,
    /// Open in a tab behind this one: a click with Ctrl (Command) or the middle button.
    OpenBehind,
    Play,
}

impl CardAction {
    pub(crate) fn of_click(card: &Response) -> Self {
        if card.clicked_with_open_in_background() {
            Self::OpenBehind
        } else if card.clicked() {
            Self::Open
        } else {
            Self::None
        }
    }

    pub(crate) fn of(card: &Response, play: &Response) -> Self {
        if play.clicked() {
            Self::Play
        } else {
            Self::of_click(card)
        }
    }
}

/// The round play button in the lower left corner of a card's cover, named "Play" and the
/// album's name; it is painted by [`paint_card_hover`].
pub(crate) fn play_button(ui: &Ui, cover: Rect, card: Id, name: &str) -> Response {
    let rect = Rect::from_center_size(cover.left_bottom() + vec2(30.0, -30.0), Vec2::splat(40.0));
    let play = ui.interact(rect, card.with("play"), Sense::click());
    let label = format!("Play {name}");
    play.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
    widgets::hand_on_hover(&play);
    play
}

/// Darkens a card's cover a little under the pointer and shows its play button.
pub(crate) fn paint_card_hover(ui: &Ui, cover: Rect, hovered: bool, play: &Response) {
    if !hovered {
        return;
    }
    let painter = ui.painter();
    painter.rect_filled(
        cover,
        CornerRadius::same(CARD_RADIUS),
        Color32::from_black_alpha(40),
    );
    let fill = if play.hovered() {
        Color32::from_black_alpha(200)
    } else {
        Color32::from_black_alpha(150)
    };
    painter.circle_filled(play.rect.center(), 20.0, fill);
    let icon = Rect::from_center_size(play.rect.center() + vec2(1.0, 0.0), Vec2::splat(18.0));
    widgets::paint_icon(painter, icon, Icon::Play, Color32::WHITE);
}

/// An artist's name centred under their round `picture`, with `detail` under it in grey.
pub(crate) fn paint_centred_name(ui: &Ui, picture: Rect, name: &str, detail: Option<&str>) {
    let palette = widgets::palette(ui);
    let painter = ui.painter();
    let galley = widgets::one_line(
        painter,
        name,
        font(Weight::Medium, 14.5),
        palette.text,
        picture.width(),
    );
    let height = galley.size().y;
    let x = picture.center().x - galley.size().x / 2.0;
    let top = picture.bottom() + 10.0;
    painter.galley(pos2(x, top), galley, palette.text);
    if let Some(detail) = detail {
        let galley = widgets::one_line(
            painter,
            detail,
            font(Weight::Regular, 13.0),
            palette.weak_text,
            picture.width(),
        );
        let x = picture.center().x - galley.size().x / 2.0;
        painter.galley(pos2(x, top + height + 2.0), galley, palette.weak_text);
    }
}

/// A short name of a list, for widget ids.
fn list_tag(list: &ListId) -> String {
    match list {
        ListId::AllTracks => "all".to_owned(),
        ListId::RecentTracks => "recent".to_owned(),
        ListId::MostPlayed => "most-played".to_owned(),
        ListId::Album(id) => format!("album:{id}"),
        ListId::Artist(id) => format!("artist:{id}"),
        ListId::ArtistLoose(id) => format!("loose:{id}"),
        ListId::Search => "search".to_owned(),
    }
}

/// A section heading (17 pt semibold).
fn section_title(ui: &mut Ui, title: &str) {
    widgets::section_heading(ui, title, None);
    ui.add_space(6.0);
}

/// A section heading with a chevron that opens the section's page; the button is named
/// `label`. Returns whether it was clicked.
pub(crate) fn section_link(ui: &mut Ui, title: &str, label: &str) -> bool {
    widgets::section_heading(ui, title, Some(label)).clicked()
}

pub(crate) fn empty_message(ui: &mut Ui, text: &str) {
    let palette = widgets::palette(ui);
    ui.add_space(48.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(text).size(16.0).color(palette.weak_text));
    });
}

/// A group of settings as on a phone: a small grey title over a rounded card.
pub(crate) fn settings_group(
    ui: &mut Ui,
    palette: &Palette,
    title: &str,
    add: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        widgets::caption(ui, title);
    });
    ui.add_space(4.0);
    Frame::new()
        .fill(palette.control)
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(22.0);
}

/// A hairline between two rows of a settings group.
pub(crate) fn group_hairline(ui: &mut Ui, palette: &Palette) {
    ui.add_space(4.0);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        egui::Stroke::new(1.0, palette.separator),
    );
    ui.add_space(4.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grid_fills_the_width_and_finds_visible_rows() {
        let grid = Grid::new(1000.0, 25);
        assert_eq!(grid.columns, 4);
        let filled = grid.columns as f32 * grid.card + (grid.columns as f32 - 1.0) * grid.gap;
        assert!((filled - 1000.0).abs() < 0.01, "{grid:?}");
        assert_eq!(grid.rows, 7);
        assert_eq!(grid.visible_rows(0.0, grid.row_height * 1.5), 0..2);
        assert_eq!(grid.visible_rows(grid.row_height * 4.2, 1e6), 4..7);
        assert_eq!(grid.visible_rows(1e6, 2e6), 7..7);
        let narrow = Grid::new(100.0, 3);
        assert_eq!(narrow.columns, 1);
        assert_eq!(narrow.rows, 3);
        assert_eq!(Grid::new(800.0, 0).rows, 0);
        assert!(Grid::new(800.0, 0).height().abs() < f32::EPSILON);
    }

    #[test]
    fn list_rows_are_bounded() {
        assert_eq!(visible_rows(0.0, 100.0, 40.0, 10), 0..3);
        assert_eq!(visible_rows(390.0, 900.0, 40.0, 10), 9..10);
        assert_eq!(visible_rows(-50.0, 30.0, 40.0, 10), 0..1);
        assert_eq!(visible_rows(0.0, 100.0, 40.0, 0), 0..0);
    }

    #[test]
    fn avatars_have_stable_colours_and_initials() {
        assert_eq!(avatar_colour("Abba"), avatar_colour("Abba"));
        assert_eq!(initial("  the band"), "T");
        assert_eq!(initial("坂本 光"), "坂");
        assert_eq!(initial("..."), "?");
    }

    #[test]
    fn table_columns_do_not_overlap() {
        for width in [400.0, 900.0, 1600.0] {
            let columns = table_columns(width);
            for pair in columns.windows(2) {
                assert!(pair[0].1 <= pair[1].0, "{width}: {columns:?}");
            }
            assert!(columns[3].1 <= width, "{width}: {columns:?}");
        }
    }

    #[test]
    fn album_eyebrows_show_the_genre_and_year() {
        let library = rustmusic_core::grouping::build(vec![{
            let info = rustmusic_core::library::FileInfo {
                title: Some("Song".to_owned()),
                album: Some("Record".to_owned()),
                genre: Some("Folk".to_owned()),
                year: Some(1999),
                ..Default::default()
            };
            rustmusic_core::library::track_from(Path::new("/m/a.mp3"), 1, &info)
        }]);
        let album = &library.albums[0];
        assert_eq!(album_eyebrow(album), "Folk · 1999");
        let mut bare = (**album).clone();
        bare.year = None;
        for track in &mut bare.tracks {
            Arc::make_mut(track).genre = None;
        }
        assert_eq!(album_eyebrow(&bare), "Album");
        assert_eq!(genre_and_year(&bare), None);
        bare.year = Some(2001);
        assert_eq!(genre_and_year(&bare).as_deref(), Some("2001"));
    }
}
