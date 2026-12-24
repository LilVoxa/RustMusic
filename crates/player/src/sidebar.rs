//! The sidebar: a floating pane of glass with the search field, the pages and the state of the
//! library.

use eframe::egui::load::SizedTexture;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Id, Layout, Margin, Rect, Response,
    RichText, Role, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, WidgetInfo, pos2, vec2,
};

use crate::app::{Page, PlayerApp};
use crate::formats::{count, group_thousands};
use crate::layout::{SHELL_GAP, SIDEBAR_WIDTH};
use crate::theme::{Palette, ROW_RADIUS, Weight, font};
use crate::widgets::{self, Icon, IconLook};

/// Space between the edge of the pane and what is in it.
const PADDING: f32 = 12.0;
/// Height of the part that the window can be moved by, with the name of the program.
const DRAG_HEIGHT: f32 = 50.0 + TRAFFIC_LIGHTS;
/// Height of an entry.
const NAV_ROW_HEIGHT: f32 = 36.0;
/// On macOS the window's own buttons lie over the top of the sidebar.
const TRAFFIC_LIGHTS: f32 = if cfg!(target_os = "macos") { 24.0 } else { 0.0 };

/// The hint of the search field.
const SEARCH_HINT: &str = "Search your music";
/// Height of the search field.
const SEARCH_HEIGHT: f32 = 36.0;
/// Size of its magnifier, its room from the field's left side, and the gap between it and the
/// text.
const SEARCH_ICON: f32 = 15.0;
const SEARCH_PADDING: f32 = 12.0;
const SEARCH_GAP: f32 = 8.0;

/// Where the search field and its parts were drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchFieldGeometry {
    pub field: Rect,
    pub magnifier: Rect,
    /// The row of the typed text, or of the hint while the field is empty.
    pub text: Rect,
}

impl PlayerApp {
    pub(crate) fn sidebar(&mut self, ui: &mut Ui, light: Color32) {
        let mut open: Option<Page> = None;
        let mut show_skipped = false;
        let room = egui::Panel::left("sidebar-room")
            .exact_size(SIDEBAR_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new())
            .show(ui, |ui| ui.max_rect())
            .inner;
        let pane = Rect::from_min_max(
            room.min + Vec2::splat(SHELL_GAP),
            pos2(room.right(), room.bottom() - SHELL_GAP),
        );
        self.sidebar_rect = Some(pane);
        widgets::pane(ui, "sidebar", pane, light, |ui| {
            let palette = widgets::palette(ui);
            move_window(
                ui,
                Rect::from_min_size(pane.min, vec2(pane.width(), DRAG_HEIGHT)),
            );
            let mut inner = pane.shrink(PADDING);
            inner.min.y += TRAFFIC_LIGHTS;
            ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                self.brand(ui);
                ui.add_space(10.0);
                self.search_field(ui);
                ui.add_space(12.0);

                let is_selected = |page: &Page| {
                    self.page == *page
                        || (*page == Page::Albums && matches!(self.page, Page::Album(_)))
                        || (*page == Page::Artists && matches!(self.page, Page::Artist(_)))
                };
                let mut entries = |ui: &mut Ui, items: &[(Icon, &str, Page)]| {
                    for (icon, label, page) in items {
                        if nav_item(ui, *icon, label, is_selected(page)).clicked() {
                            open = Some(page.clone());
                        }
                    }
                };
                entries(
                    ui,
                    &[
                        (Icon::Home, "Home", Page::Home),
                        (Icon::Flacora, "Flacora", Page::Flacora),
                    ],
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    widgets::caption(ui, "Library");
                });
                ui.add_space(4.0);
                entries(
                    ui,
                    &[
                        (Icon::Recent, "Recently Added", Page::RecentlyAdded),
                        (Icon::Artists, "Artists", Page::Artists),
                        (Icon::Albums, "Albums", Page::Albums),
                        (Icon::Tracks, "Tracks", Page::Tracks),
                    ],
                );
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    entries(ui, &[(Icon::Settings, "Settings", Page::Settings)]);
                    ui.add_space(8.0);
                    show_skipped = library_status(ui, self, &palette);
                });
            });
        });
        if let Some(page) = open {
            self.open_root(page);
        }
        if show_skipped {
            self.show_skipped = true;
        }
    }

    /// The icon and the name of the program.
    fn brand(&self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.add_space(6.0);
            if let Some(icon) = &self.icon {
                ui.add(
                    egui::Image::from_texture(SizedTexture::from_handle(icon))
                        .fit_to_exact_size(Vec2::splat(26.0)),
                );
            }
            ui.label(
                RichText::new("RustMusic")
                    .font(font(Weight::Display, 17.0))
                    .extra_letter_spacing(-0.3),
            );
        });
    }

    /// The search field: a capsule with a magnifier, and a cross that empties it once it has
    /// text. A click anywhere on it focuses it and opens the search page, as typing does.
    fn search_field(&mut self, ui: &mut Ui) {
        let palette = widgets::palette(ui);
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(width, SEARCH_HEIGHT), Sense::hover());
        let radius = CornerRadius::same((SEARCH_HEIGHT / 2.0) as u8);
        let painter = ui.painter();
        painter.rect(
            rect,
            radius,
            palette.control,
            Stroke::new(1.0, palette.glint),
            StrokeKind::Inside,
        );
        let has_text = !self.search.is_empty();
        let clear_room = if has_text { 34.0 } else { 12.0 };
        let icon = Rect::from_min_size(
            pos2(
                rect.left() + SEARCH_PADDING,
                rect.center().y - SEARCH_ICON / 2.0,
            ),
            Vec2::splat(SEARCH_ICON),
        );
        widgets::paint_icon(painter, icon, Icon::Search, palette.weak_text);
        let field_rect = Rect::from_min_max(
            pos2(icon.right() + SEARCH_GAP, rect.top()),
            pos2(rect.right() - clear_room, rect.bottom()),
        );
        // The whole field takes clicks (the magnifier and the room on both sides); the text
        // edit and the cross, added after it, are on top of it where they are.
        let room = ui.interact(rect, Id::unique("search-field-room"), Sense::click());
        if room.hovered() {
            ui.set_cursor_icon(egui::CursorIcon::Text);
        }
        let mut wanted = room.clicked();
        let mut text_rect = Rect::NOTHING;
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(field_rect)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                let text_font = font(Weight::Regular, 14.0);
                // The text sits at the top of the space inside the margin: the margin centres
                // it on the field. The hint is painted in the body font.
                let line = ui.fonts_mut(|fonts| {
                    let body = egui::TextStyle::Body.resolve(ui.style());
                    fonts.row_height(if has_text { &text_font } else { &body })
                });
                let top = ((SEARCH_HEIGHT - line) / 2.0).round().max(0.0) as i8;
                let output = egui::TextEdit::singleline(&mut self.search)
                    .id(Id::unique("search-field"))
                    .hint_text(SEARCH_HINT)
                    .font(text_font)
                    .frame(Frame::NONE.inner_margin(Margin {
                        top,
                        ..Margin::ZERO
                    }))
                    .desired_width(field_rect.width())
                    .min_size(vec2(0.0, SEARCH_HEIGHT))
                    .show(ui);
                let field = output.response;
                // The typed text's row where egui painted it; while the field is empty, egui
                // clips to the hint's row, so that is where the hint is.
                text_rect = if has_text {
                    Rect::from_min_size(output.galley_pos, output.galley.size())
                } else {
                    output.text_clip_rect
                };
                if field.changed() {
                    // The top margin is chosen before the text changes: lay the field out
                    // again with the right one.
                    ui.ctx().request_repaint();
                }
                if self.focus_search {
                    field.request_focus();
                    self.focus_search = false;
                }
                wanted |= field.clicked() || field.changed();
                if field.has_focus() {
                    ui.painter().rect_stroke(
                        rect,
                        radius,
                        Stroke::new(1.5, palette.accent_text.gamma_multiply(0.7)),
                        StrokeKind::Inside,
                    );
                }
            },
        );
        self.search_field_geometry = Some(SearchFieldGeometry {
            field: rect,
            magnifier: icon,
            text: text_rect,
        });
        if has_text {
            let centre = pos2(rect.right() - 18.0, rect.center().y);
            let clear = Rect::from_center_size(centre, Vec2::splat(24.0));
            let mut child = ui.new_child(UiBuilder::new().max_rect(clear));
            let look = IconLook::Plain;
            if widgets::icon_button(&mut child, Icon::Close, "Clear the search", 24.0, look)
                .clicked()
            {
                self.search.clear();
                wanted = true;
            }
        }
        if wanted {
            self.open_search();
        }
    }
}

/// Lets the window be moved by `rect`, and maximised with a double click, as by a title bar.
fn move_window(ui: &Ui, rect: Rect) {
    let drag = ui.interact(rect, Id::unique("sidebar-drag"), Sense::click_and_drag());
    if drag.double_clicked() {
        let maximised = ui.input(|input| input.viewport().maximized.unwrap_or(false));
        ui.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximised));
    } else if drag.drag_started_by(egui::PointerButton::Primary) {
        ui.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
}

/// An entry of the sidebar.
fn nav_item(ui: &mut Ui, icon: Icon, label: &str, selected: bool) -> Response {
    let palette = widgets::palette(ui);
    let size = vec2(ui.available_width(), NAV_ROW_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    widgets::hand_on_hover(&response);
    let painter = ui.painter();
    let corners = CornerRadius::same(ROW_RADIUS);
    if selected {
        painter.rect_filled(rect, corners, palette.selected);
    } else if response.hovered() {
        painter.rect_filled(rect, corners, palette.hover);
    }
    let centre = pos2(rect.left() + 20.0, rect.center().y);
    let icon_rect = Rect::from_center_size(centre, Vec2::splat(17.0));
    widgets::paint_icon(painter, icon_rect, icon, palette.accent_text);
    let weight = if selected {
        Weight::Semibold
    } else {
        Weight::Regular
    };
    painter.text(
        pos2(rect.left() + 40.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font(weight, 14.0),
        palette.text,
    );
    response
}

/// The state of the library at the bottom of the sidebar (in a bottom-up layout): the files
/// that could not be read, then the scan progress or the numbers. Returns whether the link
/// to the files that could not be read was clicked.
fn library_status(ui: &mut Ui, app: &PlayerApp, palette: &Palette) -> bool {
    let mut clicked = false;
    let line = |ui: &mut Ui, text: String| {
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(RichText::new(text).size(12.0).color(palette.weak_text));
        });
    };
    let skipped = app
        .library
        .as_ref()
        .map_or(0, |library| library.loaded.skipped.len());
    if skipped > 0 {
        let text = count(skipped, "file could not be read", "files could not be read");
        let response = ui.horizontal(|ui| {
            ui.add_space(12.0);
            // Brighter under the pointer (known from the last frame: the text is laid out
            // before this frame's hover is known).
            let id = ui.next_auto_id();
            let hovered = ui
                .ctx()
                .read_response(id)
                .is_some_and(|last| last.hovered());
            let colour = if hovered {
                palette.text
            } else {
                palette.weak_text
            };
            let text = RichText::new(text).size(12.0).color(colour).underline();
            let link = ui
                .add(egui::Label::new(text).sense(Sense::click()))
                .on_hover_text("Show the files that could not be read");
            widgets::hand_on_hover(&link);
            link
        });
        clicked = response.inner.clicked();
    }
    if let Some((done, total)) = app.progress {
        let fraction = if total == 0 {
            0.0
        } else {
            done as f32 / total as f32
        };
        ui.add(
            egui::ProgressBar::new(fraction)
                .desired_height(4.0)
                .fill(palette.accent)
                .corner_radius(CornerRadius::same(2))
                .animate(false),
        );
        let (done, total) = (group_thousands(done), group_thousands(total));
        line(ui, format!("Scanning: {done} of {total} files"));
    } else if app.loader.is_some() {
        line(ui, "Looking for music…".to_owned());
    } else if let Some(library) = &app.library {
        let library = &library.loaded.library;
        let tracks = count(library.tracks.len(), "track", "tracks");
        let albums = count(library.albums.len(), "album", "albums");
        line(ui, format!("{tracks} in {albums}"));
    }
    clicked
}
