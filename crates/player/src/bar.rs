//! The floating player at the bottom of the main area, and the queue panel.

use std::time::Duration;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Id, Layout, Popup, Pos2, Rect, RichText, Role,
    ScrollArea, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, WidgetInfo, pos2, vec2,
};
use rustmusic_core::models::Track;

use crate::app::{Page, PlayerApp};
use crate::formats::{self, format_seconds, group_thousands};
use crate::glass;
use crate::layout::{QUEUE_WIDTH, SHELL_GAP};
use crate::playback::Status;
use crate::queue::RepeatMode;
use crate::theme::{ROW_RADIUS, THUMB_RADIUS, Weight, font};
use crate::titlebar;
use crate::views::track_artist;
use crate::widgets::{self, Icon, IconLook};

/// Height of the floating player.
pub const PILL_HEIGHT: f32 = 60.0;
/// Space between the floating player and the bottom of the window.
pub const PILL_GAP: f32 = 14.0;
/// Room at the bottom of the window covered by the floating player.
pub const PILL_SPACE: f32 = PILL_HEIGHT + PILL_GAP;
/// Seconds an arrow key moves the position by, on the seek line.
const SEEK_STEP: f32 = 5.0;
/// Widest the floating player gets.
const PILL_MAX_WIDTH: f32 = 820.0;
/// Below this width the volume line is left out (the mute button stays).
const PILL_COMPACT: f32 = 600.0;
/// Below this width shuffle, repeat and mute are left out too.
const PILL_TINY: f32 = 470.0;
/// Space between the edge of the queue's pane and what is in it.
const QUEUE_PADDING: Vec2 = vec2(14.0, 18.0);
/// Height of a queue row.
const QUEUE_ROW: f32 = 54.0;

/// A piece of the second line of the playing track: a name, or the separator between them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Piece {
    text: String,
    /// The page it opens, when it is a link.
    link: Option<Link>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Link {
    page: Page,
    /// Its name for screen readers.
    label: String,
    tooltip: &'static str,
}

/// The pieces of the second line, in reading order: the artist, the separator and the album,
/// leaving out what the track does not have; a name is a link when its page is known.
fn subtitle_pieces(
    artist: &str,
    artist_page: Option<Page>,
    album: Option<&str>,
    album_page: Option<Page>,
) -> Vec<Piece> {
    let artist = artist.trim();
    let album = album.map(str::trim).filter(|album| !album.is_empty());
    let mut pieces = Vec::new();
    if !artist.is_empty() {
        pieces.push(Piece {
            text: artist.to_owned(),
            link: artist_page.map(|page| Link {
                page,
                label: format!("Artist: {artist}"),
                tooltip: "Show the artist",
            }),
        });
    }
    if let Some(album) = album {
        if !pieces.is_empty() {
            pieces.push(Piece {
                text: " — ".to_owned(),
                link: None,
            });
        }
        pieces.push(Piece {
            text: album.to_owned(),
            link: album_page.map(|page| Link {
                page,
                label: format!("Album: {album}"),
                tooltip: "Show the album",
            }),
        });
    }
    pieces
}

/// What the links of the second line did in a frame.
#[derive(Debug, Default)]
struct Links {
    /// Where their texts are.
    rects: Vec<Rect>,
    /// The label of the one under the pointer.
    hovered: Option<String>,
    /// The page of the one clicked.
    clicked: Option<Page>,
}

/// How two names needing `first` and `second` points share `room`: both whole when they fit;
/// otherwise each gets what it needs up to half of the room, and the rest goes to the other.
fn share_width(first: f32, second: f32, room: f32) -> (f32, f32) {
    let room = room.max(2.0);
    if first + second <= room {
        return (first, second);
    }
    let half = room / 2.0;
    if first <= half {
        (first, room - first)
    } else if second <= half {
        (room - second, second)
    } else {
        (half, half)
    }
}

impl PlayerApp {
    /// Draws the floating player centred at the bottom of `area` (the main area), over the
    /// page.
    pub(crate) fn player_pill(&mut self, ctx: &egui::Context, area: Rect) {
        let width = (area.width() - 32.0).clamp(260.0, PILL_MAX_WIDTH);
        let pos = pos2(
            area.center().x - width / 2.0,
            area.bottom() - PILL_GAP - PILL_HEIGHT,
        );
        egui::Area::new(Id::unique("player-pill"))
            .order(egui::Order::Middle)
            .fixed_pos(pos)
            .constrain(false)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(width, PILL_HEIGHT), Sense::hover());
                self.draw_pill(ui, rect);
            });
    }

    fn draw_pill(&mut self, ui: &mut Ui, rect: Rect) {
        let palette = widgets::palette(ui);
        let id = Id::unique("player-pill");
        let radius = PILL_HEIGHT / 2.0;
        glass::surface(ui.painter(), id, rect, radius, glass::Kind::Bar, &palette);

        let compact = rect.width() < PILL_COMPACT;
        let tiny = rect.width() < PILL_TINY;
        let controls_width = if tiny { 112.0 } else { 178.0 };
        // Very narrow: only the queue button is left on the right (no mute), for the title.
        let volume_width = if tiny {
            36.0
        } else if compact {
            72.0
        } else {
            154.0
        };
        let left = Rect::from_min_size(
            pos2(rect.left() + 14.0, rect.top()),
            vec2(controls_width, rect.height()),
        );
        let right = Rect::from_min_max(
            pos2(rect.right() - 14.0 - volume_width, rect.top()),
            pos2(rect.right() - 14.0, rect.bottom()),
        );
        let block = Rect::from_min_max(
            pos2(left.right() + 8.0, rect.top() + 6.0),
            pos2(right.left() - 8.0, rect.bottom() - 6.0),
        );
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(left)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| self.transport(ui, tiny),
        );
        self.now_playing(ui, block);
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(right)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| self.volume_controls(ui, compact, tiny),
        );
    }

    /// Shuffle, previous, play or pause, next, repeat.
    fn transport(&mut self, ui: &mut Ui, tiny: bool) {
        ui.spacing_mut().item_spacing.x = 2.0;
        // A restored queue whose current track is gone can still be started.
        let has_track = !self.playback.queue().is_empty();
        if !tiny {
            let (look, label) = if self.playback.shuffle() {
                (IconLook::On, "Shuffle: on")
            } else {
                (IconLook::Plain, "Shuffle: off")
            };
            if widgets::icon_button(ui, Icon::Shuffle, label, 30.0, look).clicked() {
                self.toggle_shuffle();
            }
        }
        ui.add_enabled_ui(has_track, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if widgets::icon_button_scaled(
                ui,
                Icon::Previous,
                "Previous",
                34.0,
                0.5,
                IconLook::Strong,
            )
            .clicked()
            {
                self.playback.previous();
            }
            let (icon, label) = if self.playback.status() == Status::Playing {
                (Icon::Pause, "Pause")
            } else {
                (Icon::Play, "Play")
            };
            if widgets::icon_button_scaled(ui, icon, label, 38.0, 0.66, IconLook::Strong).clicked()
            {
                self.playback.toggle();
            }
            if widgets::icon_button_scaled(ui, Icon::Next, "Next", 34.0, 0.5, IconLook::Strong)
                .clicked()
            {
                self.playback.next();
            }
        });
        if !tiny {
            let repeat = self.playback.repeat();
            let (icon, look) = match repeat {
                RepeatMode::Off => (Icon::Repeat, IconLook::Plain),
                RepeatMode::All => (Icon::Repeat, IconLook::On),
                RepeatMode::One => (Icon::RepeatOne, IconLook::On),
            };
            if widgets::icon_button(ui, icon, repeat.label(), 30.0, look).clicked() {
                self.cycle_repeat();
            }
        }
    }

    /// The middle of the player, painted on the player itself: the cover, title, artist and
    /// album of the playing track, with a thin line along the bottom that shows the position
    /// and seeks when clicked or dragged.
    fn now_playing(&mut self, ui: &mut Ui, block: Rect) {
        let palette = widgets::palette(ui);
        self.seek_line_active = false;
        self.hovered_player_link = None;
        let thumb = Rect::from_min_size(
            pos2(block.left() + 4.0, block.center().y - 20.0),
            Vec2::splat(40.0),
        );
        let text_left = thumb.right() + 10.0;
        let text_right = block.right() - 12.0;
        let text_width = (text_right - text_left).max(20.0);

        let Some(track) = self.playback.current().cloned() else {
            let (message, colour) = if self.playback.has_output() {
                ("Nothing playing", palette.weak_text)
            } else {
                ("No audio device found", palette.warning)
            };
            ui.interact(block, Id::unique("now-playing"), Sense::hover())
                .widget_info(|| WidgetInfo::labeled(Role::Label, true, message));
            let painter = ui.painter();
            painter.rect_filled(thumb, CornerRadius::same(THUMB_RADIUS), palette.control);
            widgets::paint_icon(
                painter,
                Rect::from_center_size(thumb.center(), Vec2::splat(18.0)),
                Icon::Note,
                palette.faint_text,
            );
            let galley = widgets::one_line(
                painter,
                message,
                font(Weight::Regular, 13.0),
                colour,
                text_width,
            );
            let y = block.center().y - galley.size().y / 2.0;
            painter.galley(pos2(text_left, y), galley, colour);
            return;
        };

        // The seek line: its hit area is 14 points high, along the bottom of the block.
        let line_y = block.bottom() - 3.5;
        let line_left = text_left;
        let line_right = text_right;
        let hit = Rect::from_min_max(
            pos2(line_left - 4.0, block.bottom() - 12.0),
            pos2(line_right + 4.0, block.bottom() + 2.0),
        );

        let artist = track_artist(&track).to_owned();
        let label = if artist.is_empty() {
            format!("Now playing: {}", track.title)
        } else {
            format!("Now playing: {} by {artist}", track.title)
        };
        let open_area = Rect::from_min_max(block.min, pos2(block.right(), hit.top()));
        let response = ui.interact(open_area, Id::unique("now-playing"), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
        let response = response.on_hover_text("Show the album");
        widgets::hand_on_hover(&response);

        // The second line, with its links. Where a name's text and the seek line's hit area
        // meet, the name wins (see below).
        let top = block.top() + 5.0;
        let title_font = font(Weight::Medium, 13.5);
        let title_height = widgets::one_line(
            ui.painter(),
            &track.title,
            title_font.clone(),
            palette.text,
            text_width,
        )
        .size()
        .y;
        let subtitle_top = top + title_height + 1.0;
        let mut links = Links::default();
        if self.playback.has_output() {
            links = self.subtitle(ui, &track, pos2(text_left, subtitle_top), text_width);
        } else {
            let warning =
                Rect::from_min_size(pos2(text_left, subtitle_top), vec2(text_width, 15.0));
            ui.interact(warning, Id::unique("no-device"), Sense::hover())
                .widget_info(|| WidgetInfo::labeled(Role::Label, true, "No audio device found"));
            widgets::paint_line(
                ui.painter(),
                pos2(text_left, subtitle_top),
                "No audio device found",
                font(Weight::Regular, 12.0),
                palette.warning,
                text_width,
            );
        }

        let duration = self
            .playback
            .duration()
            .map_or(0.0, |duration| duration.as_secs_f32());
        let position = self.playback.position().as_secs_f32().min(duration);
        let can_seek = duration > 0.0 && self.playback.status() != Status::Stopped;
        // The lower part of a name lies in the seek line's hit area: while the pointer is on a
        // name (and the line is not being dragged), the line does not take the pointer, so the
        // name gets the hover and the click. egui gives a click to the top-most of two click
        // targets but marks both as hovered, so the line has to step aside here.
        let on_name = self.seek_drag.is_none()
            && ui
                .ctx()
                .pointer_hover_pos()
                .is_some_and(|pointer| links.rects.iter().any(|rect| rect.contains(pointer)));
        let seek_here = can_seek && !on_name;
        let sense = if seek_here {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        };
        let seek = ui.interact(hit, Id::unique("seek"), sense);
        // A click jumps to the place clicked.
        if seek_here {
            widgets::hand_on_hover(&seek);
        }
        let mut value = self.seek_drag.unwrap_or(position);
        let mut target = None;
        if seek_here {
            if (seek.dragged() || seek.clicked() || seek.drag_stopped())
                && let Some(pointer) = seek.interact_pointer_pos()
            {
                let fraction =
                    ((pointer.x - line_left) / (line_right - line_left).max(1.0)).clamp(0.0, 1.0);
                value = fraction * duration;
            }
            if seek.dragged() {
                self.seek_drag = Some(value);
            }
            if seek.drag_stopped() || seek.clicked() {
                self.seek_drag = None;
                target = Some(value);
            }
        }
        if can_seek {
            let steps = widgets::arrow_steps(ui, &seek);
            if steps != 0.0 {
                value = (value + steps * SEEK_STEP).clamp(0.0, duration);
                target = Some(value);
            }
        }
        let shown = f64::from(value);
        seek.widget_info(|| WidgetInfo::slider(can_seek, shown, "Seek"));
        let seeking = seek_here && (seek.hovered() || seek.dragged() || seek.has_focus());
        self.seek_line_active = seeking;
        self.hovered_player_link = links.hovered.clone();

        let cover = self.track_cover(&track);
        widgets::paint_cover_on(ui, thumb, cover, THUMB_RADIUS, palette.control);
        let painter = ui.painter();

        // On hover of the line, the times take the end of the title row.
        let times = seeking.then(|| {
            widgets::one_line(
                painter,
                &format!(
                    "{} / {}",
                    format_seconds(f64::from(value)),
                    format_seconds(f64::from(duration))
                ),
                font(Weight::Medium, 11.5),
                palette.weak_text,
                120.0,
            )
        });
        let times_width = times.as_ref().map_or(0.0, |galley| galley.size().x + 10.0);
        widgets::paint_line(
            painter,
            pos2(text_left, top),
            &track.title,
            title_font,
            palette.text,
            text_width - times_width,
        );
        if let Some(times) = times {
            let size = times.size();
            painter.galley(
                pos2(text_right - size.x, top + (title_height - size.y) / 2.0),
                times,
                palette.weak_text,
            );
        }

        // The line itself: thin, thicker with the accent while the pointer is on it.
        let thickness = if seeking { 4.0 } else { 2.0 };
        let rail = Rect::from_min_max(
            pos2(line_left, line_y - thickness / 2.0),
            pos2(line_right, line_y + thickness / 2.0),
        );
        let rounding = CornerRadius::same(2);
        painter.rect_filled(rail, rounding, palette.text.gamma_multiply(0.14));
        if duration > 0.0 {
            let fraction = (value / duration).clamp(0.0, 1.0);
            let filled = Rect::from_min_max(
                rail.min,
                pos2(rail.left() + rail.width() * fraction, rail.bottom()),
            );
            let fill = if seeking {
                palette.accent
            } else {
                palette.text.gamma_multiply(0.62)
            };
            painter.rect_filled(filled, rounding, fill);
            if seek.dragged() {
                painter.circle_filled(pos2(filled.right(), line_y), 5.0, palette.text);
            }
        }

        if let Some(target) = target {
            let target = Duration::try_from_secs_f32(target.max(0.0)).unwrap_or_default();
            self.playback.seek(target);
        }
        if let Some(page) = links.clicked {
            self.open(page);
        } else if response.clicked()
            && let Some(album) = self
                .library
                .as_ref()
                .and_then(|library| library.album_of(&track))
                .map(|album| album.id.clone())
        {
            self.open(Page::Album(album));
        }
    }

    /// Paints the second line of the playing track at `pos`, within `width`: the artist, a
    /// separator and the album, each a link to its page when there is one. A link under the
    /// pointer is painted in the text colour and underlined.
    fn subtitle(&self, ui: &mut Ui, track: &Track, pos: Pos2, width: f32) -> Links {
        let palette = widgets::palette(ui);
        let library = self.library.as_ref();
        let artist = track_artist(track);
        let artist_page = library
            .filter(|_| !artist.trim().is_empty())
            .and_then(|library| library.artist_named(artist))
            .map(|artist| Page::Artist(artist.id.clone()));
        let album_page = library
            .and_then(|library| library.album_of(track))
            .map(|album| Page::Album(album.id.clone()));
        let pieces = subtitle_pieces(artist, artist_page, track.album.as_deref(), album_page);
        let line_font = font(Weight::Regular, 12.0);
        let painter = ui.painter().clone();
        let natural = |text: &str| {
            widgets::one_line(
                &painter,
                text,
                line_font.clone(),
                palette.weak_text,
                f32::INFINITY,
            )
            .size()
            .x
        };
        // The names share the room left by the separator: each gets what it needs up to half
        // of it, and what the other leaves.
        let needs: Vec<f32> = pieces.iter().map(|piece| natural(&piece.text)).collect();
        let mut widths = needs.clone();
        if let [artist, separator, album] = needs.as_slice() {
            let (first, second) = share_width(*artist, *album, width - separator);
            widths = vec![first, *separator, second];
        } else if let Some(only) = widths.first_mut() {
            *only = only.min(width);
        }
        // A line that reads right to left starts with the artist on the right.
        let joined: String = pieces.iter().map(|piece| piece.text.as_str()).collect();
        let mut order: Vec<usize> = (0..pieces.len()).collect();
        if formats::reads_right_to_left(&joined) {
            order.reverse();
        }
        let mut x = pos.x;
        let mut links = Links::default();
        for index in order {
            let (Some(piece), Some(&room)) = (pieces.get(index), widths.get(index)) else {
                continue;
            };
            let galley =
                |colour| widgets::one_line(&painter, &piece.text, line_font.clone(), colour, room);
            let plain = galley(palette.weak_text);
            let rect = Rect::from_min_size(pos2(x, pos.y), plain.size());
            x = rect.right();
            let Some(link) = &piece.link else {
                painter.galley(rect.min, plain, palette.weak_text);
                continue;
            };
            let response = ui.interact(
                rect,
                Id::unique(("now-playing-link", index)),
                Sense::click(),
            );
            response.widget_info(|| WidgetInfo::labeled(Role::Link, true, &link.label));
            widgets::hand_on_hover(&response);
            links.rects.push(rect);
            if response.hovered() {
                painter.galley(rect.min, galley(palette.text), palette.text);
                painter.hline(
                    rect.x_range(),
                    rect.bottom() - 1.5,
                    Stroke::new(1.0, palette.text),
                );
                links.hovered = Some(link.label.clone());
            } else {
                painter.galley(rect.min, plain, palette.weak_text);
            }
            let response = response.on_hover_text(link.tooltip);
            if response.clicked() {
                links.clicked = Some(link.page.clone());
            }
        }
        links
    }

    /// Right to left: the queue button, the volume line (not when `compact`), mute (not when
    /// `tiny`).
    fn volume_controls(&mut self, ui: &mut Ui, compact: bool, tiny: bool) {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (look, label) = if self.show_queue {
            (IconLook::On, "Hide the queue")
        } else {
            (IconLook::Plain, "Show the queue")
        };
        if widgets::icon_button(ui, Icon::Queue, label, 32.0, look).clicked() {
            self.show_queue = !self.show_queue;
        }
        if !compact {
            ui.add_space(6.0);
            let mut volume = self.playback.volume();
            let response = widgets::thin_slider(ui, 76.0, &mut volume, 1.0, "Volume", true);
            if response.changed() {
                self.set_volume(volume);
            }
            if response.drag_stopped() || (response.changed() && !response.dragged()) {
                self.commit_volume();
            }
        }
        if tiny {
            return;
        }
        let (icon, label) = if self.playback.muted() || self.playback.volume() <= 0.0 {
            (Icon::Muted, "Unmute")
        } else {
            (Icon::Volume, "Mute")
        };
        if widgets::icon_button(ui, icon, label, 32.0, IconLook::Plain).clicked() {
            self.toggle_mute();
        }
    }

    /// The queue: a pane of glass on the right side of the window, like the sidebar on the
    /// left. Upcoming tracks can be
    /// removed (the cross on a row, or its menu), cleared, moved to the top (its menu) and
    /// reordered by dragging a row.
    ///
    /// It slides in: `shown` goes from 0 to 1.
    pub(crate) fn queue_panel(&mut self, ui: &mut Ui, light: Color32, shown: f32) {
        let mut action: Option<(usize, RowAction)> = None;
        let mut clear = false;
        let window = ui.max_rect();
        if self.show_queue {
            // The page makes room at once.
            egui::Panel::right("queue-room")
                .exact_size(QUEUE_WIDTH)
                .resizable(false)
                .show_separator_line(false)
                .frame(Frame::new())
                .show(ui, |_| {});
        }
        // Under the buttons of the window.
        let left = window.right() - QUEUE_WIDTH * shown;
        let panel = Rect::from_min_size(
            pos2(left, window.top() + titlebar::HEIGHT + 4.0),
            vec2(
                QUEUE_WIDTH - SHELL_GAP,
                window.height() - titlebar::HEIGHT - 4.0 - SHELL_GAP,
            ),
        );
        self.queue_rect = Some(panel);
        widgets::pane(ui, "queue", panel, light, |ui| {
            let palette = widgets::palette(ui);
            let inner = panel.shrink2(QUEUE_PADDING);
            ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
                    ui.label(
                        RichText::new("Playing Next")
                            .font(font(Weight::Bold, 20.0))
                            .extra_letter_spacing(-0.2),
                    );
                    ui.add_space(12.0);
                    // Only the count here: the visible rows are taken from the queue below, so
                    // a long queue is not copied on every frame.
                    let upcoming_len = self.playback.queue().upcoming_len();
                    let current = self.playback.current().cloned();
                    match &current {
                        Some(current) => {
                            widgets::caption(ui, "Now playing");
                            ui.add_space(2.0);
                            let width = ui.available_width();
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(width, QUEUE_ROW), Sense::hover());
                            self.current_row(ui, rect, current);
                            ui.add_space(14.0);
                        }
                        None if upcoming_len == 0 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        "Nothing is playing. Double-click a track, or select it and press Enter.",
                                    )
                                    .size(13.0)
                                    .color(palette.weak_text),
                                )
                                .wrap(),
                            );
                            return;
                        }
                        None => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Press play to start the first track.")
                                        .size(13.0)
                                        .color(palette.weak_text),
                                )
                                .wrap(),
                            );
                            ui.add_space(14.0);
                        }
                    }
                    ui.horizontal(|ui| {
                        widgets::caption(
                            ui,
                            &format!("Next up ({})", group_thousands(upcoming_len)),
                        );
                        if upcoming_len > 0 {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let button = egui::Button::new(
                                    RichText::new("Clear")
                                        .size(12.5)
                                        .color(palette.accent_text),
                                )
                                // A soft background under the pointer, none otherwise.
                                .frame_when_inactive(false);
                                if ui
                                    .add(button)
                                    .on_hover_text("Remove every track after the current one")
                                    .clicked()
                                {
                                    clear = true;
                                }
                            });
                        }
                    });
                    ui.add_space(2.0);
                    if upcoming_len == 0 {
                        let text = if self.playback.repeat() == RepeatMode::Off {
                            "This is the last track."
                        } else {
                            "The queue starts again after this track."
                        };
                        ui.label(RichText::new(text).size(13.0).color(palette.weak_text));
                        self.queue_drag = None;
                        return;
                    }
                    // The list reaches the right edge of the panel (its margin becomes padding
                    // inside it), so its scroll bar is at the panel's edge, clear of the rows.
                    let right = (panel.right() - ui.available_rect_before_wrap().right())
                        .round() as i8;
                    let reach = egui::Margin {
                        right,
                        ..egui::Margin::ZERO
                    };
                    widgets::edge_scroll(ui, reach, reach, |ui, margin| {
                        ScrollArea::vertical()
                            .id_salt("queue-list")
                            .auto_shrink([false, false])
                            .content_margin(margin)
                            .show_viewport(ui, |ui, viewport| {
                                ui.set_height(QUEUE_ROW * upcoming_len as f32);
                                let origin = ui.max_rect().min;
                                let width = ui.available_width();
                                let first = (viewport.min.y / QUEUE_ROW).floor().max(0.0) as usize;
                                let last = ((viewport.max.y / QUEUE_ROW).ceil().max(0.0) as usize)
                                    .min(upcoming_len);
                                let first = first.min(last);
                                let visible: Vec<_> = self
                                    .playback
                                    .queue()
                                    .upcoming()
                                    .skip(first)
                                    .take(last - first)
                                    .cloned()
                                    .collect();
                                for (offset, track) in (first..).zip(&visible) {
                                    let rect = Rect::from_min_size(
                                        origin + vec2(0.0, offset as f32 * QUEUE_ROW),
                                        vec2(width, QUEUE_ROW),
                                    );
                                    if let Some(row_action) = self.upcoming_row(ui, rect, offset, track)
                                    {
                                        action = Some((offset, row_action));
                                    }
                                }
                                if let Some((from, to)) = self.drag_upcoming(ui, origin, upcoming_len)
                                {
                                    action = Some((from, RowAction::MoveTo(to)));
                                }
                                if let Some((from, to)) = self.queue_drag {
                                    paint_drop_line(ui, origin, width, from, to);
                                }
                        })
                    });
                });
        });
        if clear {
            self.playback.clear_upcoming();
        }
        if let Some((offset, action)) = action {
            match action {
                RowAction::Play => self.playback.jump_ahead(offset),
                RowAction::PlayNext => self.playback.play_upcoming_next(offset),
                RowAction::Remove => {
                    self.playback.remove_upcoming(offset);
                }
                RowAction::MoveTo(to) => self.playback.move_upcoming(offset, to),
            }
        }
    }

    /// Follows the drag of an upcoming row: returns `(from, to)` when it is dropped somewhere
    /// else. `origin` is the top of the list and `count` its length.
    fn drag_upcoming(
        &mut self,
        ui: &Ui,
        origin: egui::Pos2,
        count: usize,
    ) -> Option<(usize, usize)> {
        let (from, _) = self.queue_drag?;
        let (pointer, down) =
            ui.input(|input| (input.pointer.interact_pos(), input.pointer.primary_down()));
        let target = pointer.map(|pos| {
            let row = ((pos.y - origin.y) / QUEUE_ROW).floor().max(0.0) as usize;
            row.min(count.saturating_sub(1))
        });
        if down {
            if let Some(to) = target {
                self.queue_drag = Some((from, to));
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            return None;
        }
        // Released: drop it where the pointer was last.
        let (_, to) = self.queue_drag.take()?;
        let to = target.unwrap_or(to);
        (to != from).then_some((from, to))
    }

    /// The row of the current track.
    fn current_row(&mut self, ui: &Ui, rect: Rect, track: &Track) {
        let id = Id::unique(("queue-current", &track.id));
        let label = format!("Playing: {}", track.title);
        let response = ui.interact(rect, id, Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
        if ui.is_rect_visible(rect) {
            self.paint_queue_row(ui, rect, track, true, false, 0.0);
        }
    }

    /// A row of an upcoming track, with its cross and its menu; returns what was asked for.
    fn upcoming_row(
        &mut self,
        ui: &Ui,
        rect: Rect,
        offset: usize,
        track: &Track,
    ) -> Option<RowAction> {
        let palette = widgets::palette(ui);
        let id = Id::unique(("queue-row", offset));
        let label = format!("Up next: {}", track.title);
        let response = ui.interact(rect, id, Sense::click_and_drag());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
        if response.drag_started() {
            self.queue_drag = Some((offset, offset));
        }

        // The cross and the menu button, at the right end, over the row.
        let remove_rect = Rect::from_center_size(
            pos2(rect.right() - 16.0, rect.center().y),
            Vec2::splat(26.0),
        );
        let more_rect = Rect::from_center_size(
            pos2(rect.right() - 44.0, rect.center().y),
            Vec2::splat(26.0),
        );
        let remove = ui.interact(remove_rect, id.with("remove"), Sense::click());
        let remove_label = format!("Remove {} from the queue", track.title);
        remove.widget_info(|| WidgetInfo::labeled(Role::Button, true, &remove_label));
        let remove = remove.on_hover_text("Remove from the queue");
        widgets::hand_on_hover(&remove);
        let more = ui.interact(more_rect, id.with("more"), Sense::click());
        let more_label = format!("Queue options for {}", track.title);
        more.widget_info(|| WidgetInfo::labeled(Role::Button, true, &more_label));
        let more = more.on_hover_text("More");
        widgets::hand_on_hover(&more);

        let menu = |ui: &mut Ui| {
            let mut chosen = None;
            if widgets::menu_item(ui, "Play Now").clicked() {
                chosen = Some(RowAction::Play);
            }
            if offset > 0 && widgets::menu_item(ui, "Play Next").clicked() {
                chosen = Some(RowAction::PlayNext);
            }
            widgets::menu_separator(ui);
            if widgets::menu_item(ui, "Remove from Queue").clicked() {
                chosen = Some(RowAction::Remove);
            }
            chosen
        };
        let mut action =
            widgets::glass_menu(Popup::menu(&more), menu).and_then(|shown| shown.inner);
        if let Some(shown) = widgets::glass_menu(Popup::context_menu(&response), menu) {
            action = action.or(shown.inner);
        }
        let menu_open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&more))
            || Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));
        if remove.clicked() {
            action = Some(RowAction::Remove);
        } else if response.double_clicked() {
            action = Some(RowAction::Play);
        }

        if ui.is_rect_visible(rect) {
            let hovered = response.hovered() || remove.hovered() || more.hovered() || menu_open;
            let dragged = self.queue_drag.is_some_and(|(from, _)| from == offset);
            if hovered && !dragged {
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(ROW_RADIUS), palette.hover);
            }
            let room = if hovered { 64.0 } else { 0.0 };
            self.paint_queue_row(ui, rect, track, false, hovered || dragged, room);
            if hovered && !dragged {
                let painter = ui.painter();
                for (button, icon) in [(&remove, Icon::Close), (&more, Icon::More)] {
                    let highlighted = button.hovered() || (icon == Icon::More && menu_open);
                    if highlighted {
                        painter.circle_filled(button.rect.center(), 13.0, palette.selected);
                    }
                    let colour = if button.hovered() {
                        palette.text
                    } else {
                        palette.weak_text
                    };
                    widgets::paint_icon(
                        painter,
                        Rect::from_center_size(button.rect.center(), Vec2::splat(16.0)),
                        icon,
                        colour,
                    );
                }
            }
            if dragged {
                ui.painter().rect_stroke(
                    rect.shrink(1.0),
                    CornerRadius::same(ROW_RADIUS),
                    Stroke::new(1.0, palette.accent_text.gamma_multiply(0.6)),
                    StrokeKind::Inside,
                );
            }
        }
        action
    }

    /// Paints a queue row: the cover, the title and the artist. `room` is kept free at the
    /// right end (for the buttons).
    fn paint_queue_row(
        &mut self,
        ui: &Ui,
        rect: Rect,
        track: &Track,
        current: bool,
        hovered: bool,
        room: f32,
    ) {
        let palette = widgets::palette(ui);
        let thumb = Rect::from_min_size(rect.left_top() + vec2(6.0, 7.0), Vec2::splat(40.0));
        let cover = self.track_cover(track);
        widgets::paint_cover(ui, thumb, cover, THUMB_RADIUS);
        let painter = ui.painter();
        let left = thumb.right() + 12.0;
        let width = rect.right() - left - 8.0 - room;
        if !current && !hovered {
            widgets::row_hairline(painter, rect, left - rect.left(), &palette);
        }
        let colour = if current {
            palette.accent_text
        } else {
            palette.text
        };
        let h = widgets::paint_line(
            painter,
            pos2(left, rect.top() + 9.0),
            &track.title,
            font(Weight::Medium, 13.5),
            colour,
            width,
        );
        widgets::paint_line(
            painter,
            pos2(left, rect.top() + 11.0 + h),
            track_artist(track),
            font(Weight::Regular, 12.5),
            palette.weak_text,
            width,
        );
    }
}

/// What a row of the queue asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowAction {
    /// Play it now.
    Play,
    /// Move it to the top of the queue.
    PlayNext,
    Remove,
    /// Move it to this place (counted from the first upcoming track).
    MoveTo(usize),
}

/// Paints where a dragged row would go: a line above or below the row at `to`.
fn paint_drop_line(ui: &Ui, origin: egui::Pos2, width: f32, from: usize, to: usize) {
    if from == to {
        return;
    }
    let palette = widgets::palette(ui);
    let row = if to > from { to + 1 } else { to };
    let y = origin.y + row as f32 * QUEUE_ROW;
    ui.painter().hline(
        (origin.x + 4.0)..=(origin.x + width - 4.0),
        y,
        Stroke::new(2.0, palette.accent_text),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_second_line_links_what_has_a_page() {
        let artist = Page::Artist("a".to_owned());
        let album = Page::Album("b".to_owned());
        let pieces = subtitle_pieces(
            "Sunset Drive",
            Some(artist.clone()),
            Some("Golden Hour"),
            Some(album.clone()),
        );
        let texts: Vec<&str> = pieces.iter().map(|piece| piece.text.as_str()).collect();
        assert_eq!(texts, ["Sunset Drive", " — ", "Golden Hour"]);
        let links: Vec<Option<(&Page, &str, &str)>> = pieces
            .iter()
            .map(|piece| {
                piece
                    .link
                    .as_ref()
                    .map(|link| (&link.page, link.label.as_str(), link.tooltip))
            })
            .collect();
        assert_eq!(
            links,
            [
                Some((&artist, "Artist: Sunset Drive", "Show the artist")),
                None,
                Some((&album, "Album: Golden Hour", "Show the album")),
            ]
        );

        // No album: the artist alone, without a separator.
        let pieces = subtitle_pieces("Sunset Drive", Some(artist.clone()), None, None);
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0].text, "Sunset Drive");
        let pieces = subtitle_pieces("Sunset Drive", Some(artist), Some("  "), None);
        assert_eq!(pieces.len(), 1);

        // No page known (no artist page, no album, library loading): plain text.
        let pieces = subtitle_pieces("Sunset Drive", None, Some("Golden Hour"), None);
        assert_eq!(pieces.len(), 3);
        assert!(pieces.iter().all(|piece| piece.link.is_none()));

        // No artist: the album alone.
        let pieces = subtitle_pieces("", None, Some("Golden Hour"), Some(album));
        assert_eq!(pieces.len(), 1);
        assert!(pieces[0].link.is_some());
    }

    #[test]
    fn two_names_share_the_room_without_pushing_each_other_out() {
        assert_eq!(share_width(40.0, 50.0, 100.0), (40.0, 50.0));
        // The short one keeps its width, the long one takes the rest.
        assert_eq!(share_width(30.0, 200.0, 100.0), (30.0, 70.0));
        assert_eq!(share_width(200.0, 30.0, 100.0), (70.0, 30.0));
        // Both long: half each.
        assert_eq!(share_width(150.0, 200.0, 100.0), (50.0, 50.0));
    }
}
