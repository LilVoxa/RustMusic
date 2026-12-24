//! The home page: shelves of what was played and added lately.

use std::sync::Arc;

use eframe::egui::{
    Color32, Id, Margin, Rect, Role, ScrollArea, Sense, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use rustmusic_core::models::{Album, Artist, Track};

use crate::app::{LibraryView, ListId, Page, PlayerApp};
use crate::layout;
use crate::pages::{
    CardAction, RowKind, album_cover_request, album_eyebrow, empty_message, paint_card_hover,
    paint_centred_name, play_button, scroll_page, section_link,
};
use crate::theme::{CARD_RADIUS, Weight, font};
use crate::widgets;

/// Height of a row of the tracks.
const ROW_HEIGHT: f32 = 60.0;
/// The two kinds of album shelves: the width their cards aim for, the space between them and
/// the height of their text.
const LARGE: ShelfLook = ShelfLook {
    name: "home-added",
    target: 280.0,
    gap: 24.0,
    text: 66.0,
    text_above: true,
};
const SMALL: ShelfLook = ShelfLook {
    name: "home-played",
    target: 172.0,
    gap: 20.0,
    text: 50.0,
    text_above: false,
};
/// Size the round pictures of the artists aim for, and the space between them.
const ARTIST_PICTURE_TARGET: f32 = 150.0;
const ARTIST_GAP: f32 = 28.0;
/// How many albums, rows of tracks and artists are shown.
const ALBUMS: usize = 12;
const TRACK_ROWS: usize = 4;
const ARTISTS: usize = 12;
/// The most tracks a shelf of tracks has: its rows in four columns.
pub const MOST_TRACKS: usize = TRACK_ROWS * 4;

struct ShelfLook {
    name: &'static str,
    target: f32,
    gap: f32,
    text: f32,
    text_above: bool,
}

impl PlayerApp {
    pub(crate) fn home_page(&mut self, ui: &mut Ui, library: &Arc<LibraryView>) {
        let shown = scroll_page(ui, "home", self.page_reach(), |ui| {
            self.page_head(ui);
            let app = &mut *self;
            if library.tracks().is_empty() {
                empty_message(
                    ui,
                    "No music yet. Tracks appear here when the music folder holds audio files.",
                );
                return;
            }
            let mut open: Option<Page> = None;
            let played = app.played(library);
            let albums: Vec<&Arc<Album>> = played
                .albums
                .iter()
                .filter_map(|&index| library.loaded.library.albums.get(index))
                .collect();
            if !albums.is_empty() {
                widgets::section_heading(ui, "Recently Played", None);
                ui.add_space(12.0);
                app.album_shelf(ui, &albums, &SMALL);
                ui.add_space(24.0);
            }
            let albums: Vec<&Arc<Album>> = library.recent_albums().take(ALBUMS).collect();
            if !albums.is_empty() {
                if section_link(ui, "Recently Added", "Show all recently added albums") {
                    open = Some(Page::RecentlyAdded);
                }
                ui.add_space(12.0);
                app.album_shelf(ui, &albums, &LARGE);
                ui.add_space(24.0);
            }

            let most_played: Vec<&Arc<Track>> = played
                .tracks
                .iter()
                .filter_map(|&index| library.tracks().get(index))
                .collect();
            if most_played.is_empty() {
                if section_link(ui, "Tracks", "Show all tracks") {
                    open = Some(Page::Tracks);
                }
                ui.add_space(8.0);
                let recent = library.recent_tracks();
                app.track_shelf(ui, &ListId::RecentTracks, recent.take(MOST_TRACKS));
            } else {
                if section_link(ui, "Most Played", "Show all tracks") {
                    open = Some(Page::Tracks);
                }
                ui.add_space(8.0);
                app.track_shelf(ui, &ListId::MostPlayed, most_played.into_iter());
            }
            ui.add_space(36.0);

            let artists: Vec<(&Artist, &Arc<Album>)> =
                library.recent_artists().take(ARTISTS).collect();
            if !artists.is_empty() {
                if section_link(ui, "Artists", "Show all artists") {
                    open = Some(Page::Artists);
                }
                ui.add_space(14.0);
                app.artist_shelf(ui, &artists);
            }
            if let Some(page) = open {
                app.open(page);
            }
        });
        self.page_scroll_rect = Some(shown.inner_rect);
    }

    /// A row of album cards; the cards fill it, with the start of the next one showing when
    /// there are more.
    fn album_shelf(&mut self, ui: &mut Ui, albums: &[&Arc<Album>], look: &ShelfLook) {
        let shelf = layout::shelf(ui.available_width(), look.target, look.gap, albums.len());
        let mut action = None;
        sideways(ui, look.name, self.page_margin, |ui| {
            ui.spacing_mut().item_spacing.x = shelf.gap;
            for album in albums {
                let size = vec2(shelf.card, shelf.card + look.text);
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                match self.shelf_card(ui, rect, album, look) {
                    CardAction::None => {}
                    other => action = Some((other, album.id.clone())),
                }
            }
        });
        if let Some((action, id)) = action {
            self.card_action(action, id);
        }
    }

    /// A card of an album shelf. On a large one, a small grey line, the title and the artist
    /// over a large cover; on a small one, the title and the artist under it.
    fn shelf_card(&mut self, ui: &Ui, rect: Rect, album: &Album, look: &ShelfLook) -> CardAction {
        let palette = widgets::palette(ui);
        let id = Id::unique((look.name, &album.id));
        let response = ui.interact(rect, id, Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &album.name));
        widgets::hand_on_hover(&response);
        let width = rect.width();
        let above = if look.text_above { look.text } else { 0.0 };
        let cover_rect = Rect::from_min_size(rect.min + vec2(0.0, above), Vec2::splat(width));
        let play = play_button(ui, cover_rect, id, &album.name);
        if !ui.is_rect_visible(rect) {
            return CardAction::None;
        }
        let painter = ui.painter();
        let (mut y, title, artist) = if look.text_above {
            let line = widgets::eyebrow(painter, &album_eyebrow(album), palette.weak_text, width);
            let height = line.size().y;
            painter.galley(rect.min, line, palette.weak_text);
            (rect.top() + height + 4.0, 15.5, 14.5)
        } else {
            (cover_rect.bottom() + 9.0, 13.5, 12.5)
        };
        for (text, font, colour) in [
            (&album.name, font(Weight::Medium, title), palette.text),
            (
                &album.artist,
                font(Weight::Regular, artist),
                palette.weak_text,
            ),
        ] {
            let at = pos2(rect.left(), y);
            y += widgets::paint_line(painter, at, text, font, colour, width) + 1.0;
        }
        let cover = self.covers.get(&album.id, || album_cover_request(album));
        widgets::paint_cover(ui, cover_rect, cover, CARD_RADIUS);
        paint_card_hover(ui, cover_rect, response.hovered() || play.hovered(), &play);
        CardAction::of(&response, &play)
    }

    /// Tracks as a grid of compact rows, filled column by column; the columns share the width
    /// evenly.
    fn track_shelf<'a>(
        &mut self,
        ui: &mut Ui,
        list: &ListId,
        tracks: impl Iterator<Item = &'a Arc<Track>>,
    ) {
        let width = ui.available_width();
        let columns = layout::track_columns(width);
        let tracks: Vec<&Arc<Track>> = tracks.take(TRACK_ROWS * columns.count).collect();
        let rows = tracks.len().div_ceil(columns.count).max(1);
        let size = vec2(width, rows as f32 * ROW_HEIGHT);
        let (area, _) = ui.allocate_exact_size(size, Sense::hover());
        for (index, track) in tracks.into_iter().enumerate() {
            let (column, row) = (index / rows, index % rows);
            let rect = Rect::from_min_size(
                area.min + vec2(columns.left(column), row as f32 * ROW_HEIGHT),
                vec2(columns.width, ROW_HEIGHT),
            );
            let hairline = row + 1 < rows;
            self.track_row(
                ui,
                rect,
                list,
                index,
                track,
                RowKind::Compact { hairline },
                None,
            );
        }
    }

    /// A row of round pictures of artists with their names.
    fn artist_shelf(&mut self, ui: &mut Ui, artists: &[(&Artist, &Arc<Album>)]) {
        let shelf = layout::shelf(
            ui.available_width(),
            ARTIST_PICTURE_TARGET,
            ARTIST_GAP,
            artists.len(),
        );
        let size = shelf.card;
        let mut open = None;
        sideways(ui, "home-artists", self.page_margin, |ui| {
            ui.spacing_mut().item_spacing.x = shelf.gap;
            for (artist, album) in artists {
                let (rect, response) =
                    ui.allocate_exact_size(vec2(size, size + 34.0), Sense::click());
                response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &artist.name));
                widgets::hand_on_hover(&response);
                match CardAction::of_click(&response) {
                    CardAction::None => {}
                    action => open = Some((action, artist.id.clone())),
                }
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let picture = Rect::from_min_size(rect.min, Vec2::splat(size));
                self.paint_artist_picture(ui, picture, &artist.name, Some(*album));
                if response.hovered() {
                    let shade = Color32::from_black_alpha(40);
                    let painter = ui.painter();
                    painter.circle_filled(picture.center(), size / 2.0, shade);
                }
                paint_centred_name(ui, picture, &artist.name, None);
            }
        });
        if let Some((action, id)) = open {
            self.open_as(action, Page::Artist(id));
        }
    }
}

/// Shows a row that scrolls sideways, from one edge of the page to the other: the content
/// starts and ends `margin` inside them.
fn sideways(ui: &mut Ui, name: &str, margin: f32, add_contents: impl FnOnce(&mut Ui)) {
    let side = Margin::symmetric(margin.round() as i8, 0);
    widgets::edge_scroll(ui, side, side, |ui, margin| {
        ScrollArea::horizontal()
            .id_salt(name)
            .auto_shrink([false, true])
            .content_margin(margin)
            .show(ui, |ui| {
                ui.horizontal_top(add_contents);
                // Room for the shadow of the cards.
                ui.add_space(14.0);
            })
    });
}
