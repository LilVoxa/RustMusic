//! The window's own title bar, in place of the system's: a glass capsule at the left with the
//! back button, the tabs and a `+`, a second one at the right with the window buttons, and the
//! rest of the bar to move the window by.

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Id, Painter, PointerButton, Rect, ResizeDirection,
    Response, Role, Sense, Stroke, Ui, ViewportCommand, WidgetInfo, pos2, vec2,
};

use crate::glass;
use crate::theme::{Palette, Weight, font};
use crate::widgets::{self, Icon, IconLook};

/// Height of the bar.
pub const HEIGHT: f32 = 44.0;

/// Height of the capsules, their distance from the top and from the sides.
const CAPSULE: f32 = 34.0;
const TOP: f32 = 6.0;
const SIDE: f32 = 10.0;
/// Room between the edge of a capsule and what it holds.
const INSET: f32 = 3.0;
/// The back and `+` buttons, and the height of a tab.
const BUTTON: f32 = 28.0;
/// Width of a window button.
const WINDOW_BUTTON: f32 = 40.0;
const TAB_MAX: f32 = 170.0;
const TAB_MIN: f32 = 64.0;
/// Free bar kept between the capsules, so the window can always be dragged.
const DRAG_GAP: f32 = 24.0;
/// Width of the resize handles along the edges.
const EDGE: f32 = 6.0;
/// The close button of Windows under the pointer.
const CLOSE_RED: Color32 = Color32::from_rgb(0xe8, 0x11, 0x23);

/// A tab as the bar shows it.
pub struct TabLabel<'a> {
    pub title: &'a str,
    pub icon: Icon,
}

/// What the bar shows.
pub struct TitleBar<'a> {
    pub tabs: &'a [TabLabel<'a>],
    pub active: usize,
    pub can_go_back: bool,
    pub can_add_tab: bool,
    pub maximised: bool,
    /// False on macOS, whose own buttons stay.
    pub window_buttons: bool,
}

/// What was done on the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Back,
    Select(usize),
    Close(usize),
    NewTab,
    Minimise,
    ToggleMaximise,
    CloseWindow,
    /// The bar was dragged: the caller sends `ViewportCommand::StartDrag`.
    DragWindow,
}

/// Width of the capsule of the window buttons.
fn window_capsule_width() -> f32 {
    3.0 * WINDOW_BUTTON + 2.0 * INSET
}

/// Width of each of `count` tabs in `room`: they share it, from [`TAB_MAX`] down to
/// [`TAB_MIN`]; below that they show the icon alone and shrink further, so they always fit.
fn tab_width(room: f32, count: usize) -> f32 {
    if count == 0 {
        return 0.0;
    }
    let share = room / count as f32;
    if share >= TAB_MIN {
        share.min(TAB_MAX)
    } else {
        share
    }
}

/// Draws the bar into `rect`.
///
/// It also tells [`crate::window_frame`] where the maximise button is (Snap Layouts on
/// Windows) and takes the hover and click the system reports there, so the caller has nothing
/// more to do for it.
pub fn show(ui: &mut Ui, rect: Rect, bar: &TitleBar<'_>) -> Vec<Action> {
    let mut actions = Vec::new();
    let palette = widgets::palette(ui);
    let id = ui.scope_id().with("titlebar");

    // First, so that every button drawn after it takes the pointer before it does.
    let drag = ui.interact(rect, id.with("drag"), Sense::click_and_drag());
    // The capsules are not part of what the window is moved by, their greyed-out buttons
    // neither.
    let mut capsules = Vec::new();

    let top = rect.top() + TOP;
    let right_width = if bar.window_buttons {
        window_capsule_width()
    } else {
        0.0
    };
    let right_left = rect.right() - SIDE - right_width;

    // The left capsule: back, the tabs, `+`; none without tabs (the welcome screen).
    if !bar.tabs.is_empty() {
        let left = rect.left() + SIDE;
        let fixed = 2.0 * INSET + 2.0 * BUTTON;
        let room = (right_left - DRAG_GAP - left - fixed).max(0.0);
        let tab = tab_width(room, bar.tabs.len());
        let capsule_width = fixed + tab * bar.tabs.len() as f32;
        let capsule = Rect::from_min_size(pos2(left, top), vec2(capsule_width, CAPSULE));
        capsules.push(capsule);
        glass::surface(
            ui.painter(),
            id.with("tabs-glass"),
            capsule,
            CAPSULE / 2.0,
            glass::Kind::Bar,
            &palette,
        );
        let inner_top = top + (CAPSULE - BUTTON) / 2.0;
        let mut x = left + INSET;

        let back = Rect::from_min_size(pos2(x, inner_top), vec2(BUTTON, BUTTON));
        let can_go_back = bar.can_go_back;
        let response = ui.put(back, move |ui: &mut Ui| {
            if !can_go_back {
                ui.disable();
            }
            widgets::icon_button(ui, Icon::Back, "Back", BUTTON, IconLook::Plain)
        });
        if response.clicked() {
            actions.push(Action::Back);
        }
        x += BUTTON;

        let closable = bar.tabs.len() > 1;
        for (index, label) in bar.tabs.iter().enumerate() {
            let tab_rect = Rect::from_min_size(pos2(x, inner_top), vec2(tab, BUTTON));
            if let Some(action) = show_tab(
                ui,
                id.with(("tab", index)),
                tab_rect,
                label,
                index,
                bar.active == index,
                closable,
                &palette,
            ) {
                actions.push(action);
            }
            x += tab;
        }

        let plus = Rect::from_min_size(pos2(x, inner_top), vec2(BUTTON, BUTTON));
        let response = glyph_button(
            ui,
            id.with("new-tab"),
            plus,
            "New tab",
            bar.can_add_tab,
            false,
            paint_plus,
        );
        if response.clicked() {
            actions.push(Action::NewTab);
        }
    }

    // The right capsule: the window buttons.
    if bar.window_buttons {
        let capsule = Rect::from_min_size(pos2(right_left, top), vec2(right_width, CAPSULE));
        capsules.push(capsule);
        glass::surface(
            ui.painter(),
            id.with("window-glass"),
            capsule,
            CAPSULE / 2.0,
            glass::Kind::Bar,
            &palette,
        );
        let button = |n: f32| {
            Rect::from_min_size(
                pos2(right_left + INSET + n * WINDOW_BUTTON, top + INSET),
                vec2(WINDOW_BUTTON, CAPSULE - 2.0 * INSET),
            )
        };

        let response = glyph_button(
            ui,
            id.with("minimise"),
            button(0.0),
            "Minimise",
            true,
            false,
            paint_minimise,
        );
        if response.clicked() {
            actions.push(Action::Minimise);
        }

        // Windows takes the pointer over this button for Snap Layouts: what egui cannot see
        // there comes from the window frame.
        let maximise = button(1.0);
        let scale = ui.ctx().pixels_per_point();
        // Not while a menu or a dialog lies over it: the click is meant for that.
        let over = ui.ctx().layer_id_at(maximise.center());
        let free = over.is_none_or(|layer| layer == ui.layer_id());
        crate::window_frame::set_maximise_button(free.then(|| {
            [
                (maximise.left() * scale).round() as i32,
                (maximise.top() * scale).round() as i32,
                (maximise.right() * scale).round() as i32,
                (maximise.bottom() * scale).round() as i32,
            ]
        }));
        let (system_hover, system_click) = crate::window_frame::maximise_button_state();
        let (label, paint): (&str, fn(&Painter, Rect, Color32)) = if bar.maximised {
            ("Restore", paint_restore)
        } else {
            ("Maximise", paint_maximise)
        };
        let response = glyph_button(
            ui,
            id.with("maximise"),
            maximise,
            label,
            true,
            system_hover,
            paint,
        );
        if response.clicked() || system_click {
            actions.push(Action::ToggleMaximise);
        }

        let close = button(2.0);
        let response = ui.interact(close, id.with("close"), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close"));
        let colour = if response.hovered() {
            ui.painter().rect_filled(
                close.shrink(1.0),
                CornerRadius::same(((CAPSULE - 2.0 * INSET) / 2.0) as u8),
                CLOSE_RED,
            );
            Color32::WHITE
        } else {
            palette.weak_text
        };
        paint_close(ui.painter(), close, colour);
        widgets::hand_on_hover(&response);
        if response.on_hover_text("Close").clicked() {
            actions.push(Action::CloseWindow);
        }
    } else {
        crate::window_frame::set_maximise_button(None);
    }

    let pressed = ui.input(|input| {
        input
            .pointer
            .press_origin()
            .or(input.pointer.interact_pos())
    });
    if pressed.is_some_and(|at| !capsules.iter().any(|capsule| capsule.contains(at))) {
        if drag.double_clicked() {
            actions.push(Action::ToggleMaximise);
        } else if drag.drag_started_by(PointerButton::Primary) {
            actions.push(Action::DragWindow);
        }
    }
    actions
}

/// One tab: its fill, icon, title and close button. Returns what was done on it.
#[allow(clippy::too_many_arguments)]
fn show_tab(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    label: &TabLabel<'_>,
    index: usize,
    active: bool,
    closable: bool,
    palette: &Palette,
) -> Option<Action> {
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Tab, true, active, label.title));
    widgets::hand_on_hover(&response);
    let pointer_in = ui.rect_contains_pointer(rect);
    let painter = ui.painter();
    let radius = CornerRadius::same((BUTTON / 2.0) as u8);
    if active {
        painter.rect_filled(rect.shrink(1.0), radius, palette.selected);
    } else if pointer_in {
        painter.rect_filled(rect.shrink(1.0), radius, palette.hover);
    }

    let mut action = None;
    let close_size = 18.0;
    let show_close = closable && pointer_in && rect.width() >= TAB_MIN;
    let squeezed = rect.width() < TAB_MIN - 0.5;
    let icon_size = 14.0;
    let icon_left = if squeezed {
        rect.center().x - icon_size / 2.0
    } else {
        rect.left() + 10.0
    };
    let icon = Rect::from_min_size(
        pos2(icon_left, rect.center().y - icon_size / 2.0),
        vec2(icon_size, icon_size),
    );
    let colour = if active {
        palette.text
    } else {
        palette.weak_text
    };
    widgets::paint_icon(painter, icon, label.icon, colour);
    if !squeezed {
        let text_left = icon.right() + 6.0;
        let text_right = rect.right() - if show_close { close_size + 8.0 } else { 10.0 };
        let galley = widgets::one_line(
            painter,
            label.title,
            font(Weight::Medium, 13.0),
            colour,
            text_right - text_left,
        );
        let pos = pos2(text_left, rect.center().y - galley.size().y / 2.0);
        painter.galley(pos, galley, colour);
    }

    if show_close {
        let close = Rect::from_center_size(
            pos2(rect.right() - 6.0 - close_size / 2.0, rect.center().y),
            vec2(close_size, close_size),
        );
        let close_response = ui.interact(close, id.with("close"), Sense::click());
        let name = format!("Close tab {}", label.title);
        close_response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &name));
        widgets::hand_on_hover(&close_response);
        let glyph = if close_response.hovered() {
            ui.painter()
                .circle_filled(close.center(), close_size / 2.0, palette.hover);
            palette.text
        } else {
            palette.weak_text
        };
        widgets::paint_icon(ui.painter(), close.shrink(4.0), Icon::Close, glyph);
        if close_response.clicked() {
            action = Some(Action::Close(index));
        }
    }

    if action.is_none() {
        if response.middle_clicked() && closable {
            action = Some(Action::Close(index));
        } else if response.clicked() {
            action = Some(Action::Select(index));
        }
    }
    // No tooltips on tabs: a tooltip would repeat the name in the accessibility tree.
    action
}

/// A borderless button in `rect` showing a glyph painted by `paint`, with a soft fill under the
/// pointer (or when the system reports the pointer there, `system_hover`).
fn glyph_button(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    label: &str,
    enabled: bool,
    system_hover: bool,
    paint: fn(&Painter, Rect, Color32),
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, id, sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    let palette = widgets::palette(ui);
    let hovered = enabled && (response.hovered() || system_hover);
    let colour = if !enabled {
        palette.faint_text.gamma_multiply(0.6)
    } else if hovered {
        palette.text
    } else {
        palette.weak_text
    };
    if hovered {
        let radius = CornerRadius::same((rect.height() / 2.0) as u8);
        ui.painter()
            .rect_filled(rect.shrink(1.0), radius, palette.hover);
    }
    let glyph = Rect::from_center_size(rect.center(), vec2(10.0, 10.0));
    paint(ui.painter(), glyph, colour);
    if enabled {
        widgets::hand_on_hover(&response);
        response.on_hover_text(label)
    } else {
        response
    }
}

fn glyph_stroke(colour: Color32) -> Stroke {
    Stroke::new(1.3, colour)
}

fn paint_plus(painter: &Painter, rect: Rect, colour: Color32) {
    let rect = rect.expand(1.0);
    let stroke = Stroke::new(1.6, colour);
    let c = rect.center();
    painter.line_segment([pos2(rect.left(), c.y), pos2(rect.right(), c.y)], stroke);
    painter.line_segment([pos2(c.x, rect.top()), pos2(c.x, rect.bottom())], stroke);
}

fn paint_minimise(painter: &Painter, rect: Rect, colour: Color32) {
    let y = rect.center().y;
    painter.line_segment(
        [pos2(rect.left(), y), pos2(rect.right(), y)],
        glyph_stroke(colour),
    );
}

fn paint_maximise(painter: &Painter, rect: Rect, colour: Color32) {
    painter.rect_stroke(
        rect.shrink(0.5),
        CornerRadius::same(2),
        glyph_stroke(colour),
        egui::StrokeKind::Middle,
    );
}

/// Two squares, the one behind showing only its top and right edges.
fn paint_restore(painter: &Painter, rect: Rect, colour: Color32) {
    let stroke = glyph_stroke(colour);
    let offset = 2.5;
    let front = Rect::from_min_max(
        pos2(rect.left(), rect.top() + offset),
        pos2(rect.right() - offset, rect.bottom()),
    );
    painter.rect_stroke(
        front,
        CornerRadius::same(2),
        stroke,
        egui::StrokeKind::Middle,
    );
    painter.line(
        vec![
            pos2(rect.left() + offset, rect.top() + offset),
            pos2(rect.left() + offset, rect.top()),
            pos2(rect.right(), rect.top()),
            pos2(rect.right(), rect.bottom() - offset),
            pos2(rect.right() - offset, rect.bottom() - offset),
        ],
        stroke,
    );
}

fn paint_close(painter: &Painter, rect: Rect, colour: Color32) {
    let glyph = Rect::from_center_size(rect.center(), vec2(10.0, 10.0));
    let stroke = glyph_stroke(colour);
    painter.line_segment([glyph.left_top(), glyph.right_bottom()], stroke);
    painter.line_segment([glyph.right_top(), glyph.left_bottom()], stroke);
}

/// Resize handles, 6 points wide, along the edges and corners of an undecorated window; none
/// when maximised or full screen. Call it after everything else, so the handles are on top.
pub fn resize_edges(ui: &mut Ui, window: Rect) {
    let (maximised, fullscreen) = ui.input(|input| {
        let viewport = input.viewport();
        (
            viewport.maximized.unwrap_or(false),
            viewport.fullscreen.unwrap_or(false),
        )
    });
    if maximised || fullscreen {
        return;
    }
    let id = ui.scope_id().with("resize-edges");
    let corner = 2.0 * EDGE;
    let (l, r, t, b) = (window.left(), window.right(), window.top(), window.bottom());
    let handles = [
        (
            ResizeDirection::North,
            Rect::from_min_max(pos2(l + corner, t), pos2(r - corner, t + EDGE)),
        ),
        (
            ResizeDirection::South,
            Rect::from_min_max(pos2(l + corner, b - EDGE), pos2(r - corner, b)),
        ),
        (
            ResizeDirection::West,
            Rect::from_min_max(pos2(l, t + corner), pos2(l + EDGE, b - corner)),
        ),
        (
            ResizeDirection::East,
            Rect::from_min_max(pos2(r - EDGE, t + corner), pos2(r, b - corner)),
        ),
        (
            ResizeDirection::NorthWest,
            Rect::from_min_max(pos2(l, t), pos2(l + corner, t + corner)),
        ),
        (
            ResizeDirection::NorthEast,
            Rect::from_min_max(pos2(r - corner, t), pos2(r, t + corner)),
        ),
        (
            ResizeDirection::SouthWest,
            Rect::from_min_max(pos2(l, b - corner), pos2(l + corner, b)),
        ),
        (
            ResizeDirection::SouthEast,
            Rect::from_min_max(pos2(r - corner, b - corner), pos2(r, b)),
        ),
    ];
    for (direction, rect) in handles {
        // Corners are an L of the edge width, not a full square, so they do not cover buttons.
        let response = ui.interact(rect, id.with(direction_name(direction)), Sense::drag());
        let in_handle = ui.ctx().pointer_hover_pos().is_some_and(|pos| {
            !is_corner(direction)
                || pos.x <= l + EDGE
                || pos.x >= r - EDGE
                || pos.y <= t + EDGE
                || pos.y >= b - EDGE
        });
        if (response.hovered() && in_handle) || response.dragged() {
            ui.ctx().set_cursor_icon(cursor_of(direction));
        }
        if response.drag_started_by(PointerButton::Primary) && in_handle {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
}

fn is_corner(direction: ResizeDirection) -> bool {
    matches!(
        direction,
        ResizeDirection::NorthWest
            | ResizeDirection::NorthEast
            | ResizeDirection::SouthWest
            | ResizeDirection::SouthEast
    )
}

fn direction_name(direction: ResizeDirection) -> &'static str {
    match direction {
        ResizeDirection::North => "n",
        ResizeDirection::South => "s",
        ResizeDirection::East => "e",
        ResizeDirection::West => "w",
        ResizeDirection::NorthEast => "ne",
        ResizeDirection::SouthEast => "se",
        ResizeDirection::NorthWest => "nw",
        ResizeDirection::SouthWest => "sw",
    }
}

fn cursor_of(direction: ResizeDirection) -> CursorIcon {
    match direction {
        ResizeDirection::North => CursorIcon::ResizeNorth,
        ResizeDirection::South => CursorIcon::ResizeSouth,
        ResizeDirection::East => CursorIcon::ResizeEast,
        ResizeDirection::West => CursorIcon::ResizeWest,
        ResizeDirection::NorthEast => CursorIcon::ResizeNorthEast,
        ResizeDirection::SouthEast => CursorIcon::ResizeSouthEast,
        ResizeDirection::NorthWest => CursorIcon::ResizeNorthWest,
        ResizeDirection::SouthWest => CursorIcon::ResizeSouthWest,
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic
    )]

    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    struct State {
        titles: Vec<String>,
        active: usize,
        maximised: bool,
        can_do_more: bool,
        actions: Vec<Action>,
        fonts_set: bool,
    }

    fn harness(width: f32, tabs: usize) -> Harness<'static, State> {
        let state = State {
            titles: (0..tabs).map(|n| format!("Tab number {n}")).collect(),
            active: 0,
            maximised: false,
            can_do_more: true,
            actions: Vec::new(),
            fonts_set: false,
        };
        let mut harness = Harness::builder()
            .with_size(vec2(width, HEIGHT))
            // Frames as short as on a screen, so that two clicks can be a double click, and
            // enough of them for a button to settle.
            .with_step_dt(1.0 / 60.0)
            .with_max_steps(40)
            .build_ui_state(
                |ui, state: &mut State| {
                    // The bar's fonts are the project's own; egui knows them from the next frame.
                    if !state.fonts_set {
                        ui.ctx().set_fonts(crate::theme::font_definitions());
                        state.fonts_set = true;
                        ui.ctx().request_repaint();
                        return;
                    }
                    let labels: Vec<TabLabel<'_>> = state
                        .titles
                        .iter()
                        .map(|title| TabLabel {
                            title,
                            icon: Icon::Albums,
                        })
                        .collect();
                    let bar = TitleBar {
                        tabs: &labels,
                        active: state.active,
                        can_go_back: state.can_do_more,
                        can_add_tab: state.can_do_more,
                        maximised: state.maximised,
                        window_buttons: true,
                    };
                    let rect = ui.max_rect();
                    let actions = show(ui, rect, &bar);
                    state.actions.extend(actions);
                },
                state,
            );
        harness.run();
        harness
    }

    fn clicked(harness: &mut Harness<'_, State>, label: &str) -> Vec<Action> {
        harness.state_mut().actions.clear();
        harness.get_by_label(label).click();
        harness.run();
        std::mem::take(&mut harness.state_mut().actions)
    }

    #[test]
    fn a_double_click_on_a_greyed_out_button_leaves_the_window_alone() {
        // A bar of its own each time: clicks soon after one another count together.
        let twice = |label: Option<&str>| {
            let mut harness = harness(1000.0, 1);
            harness.state_mut().can_do_more = false;
            harness.run();
            let at = label.map_or(pos2(600.0, 22.0), |label| {
                harness.get_by_label(label).rect().center()
            });
            for pressed in [true, false, true, false] {
                harness.event(egui::Event::PointerMoved(at));
                harness.event(egui::Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
                harness.step();
            }
            std::mem::take(&mut harness.state_mut().actions)
        };
        assert_eq!(twice(Some("Back")), []);
        assert_eq!(twice(Some("New tab")), []);
        assert_eq!(twice(None), [Action::ToggleMaximise]);
    }

    #[test]
    fn every_button_gives_its_action() {
        let mut harness = harness(1000.0, 3);
        assert_eq!(clicked(&mut harness, "Back"), [Action::Back]);
        assert_eq!(clicked(&mut harness, "New tab"), [Action::NewTab]);
        assert_eq!(clicked(&mut harness, "Minimise"), [Action::Minimise]);
        assert_eq!(clicked(&mut harness, "Maximise"), [Action::ToggleMaximise]);
        assert_eq!(clicked(&mut harness, "Close"), [Action::CloseWindow]);
        assert_eq!(clicked(&mut harness, "Tab number 2"), [Action::Select(2)]);
    }

    #[test]
    fn restore_is_named_when_maximised() {
        let mut harness = harness(1000.0, 1);
        harness.state_mut().maximised = true;
        harness.run();
        assert_eq!(clicked(&mut harness, "Restore"), [Action::ToggleMaximise]);
        assert!(harness.query_by_label("Maximise").is_none());
    }

    #[test]
    fn a_tab_is_closed_by_its_button_under_the_pointer() {
        let mut harness = harness(1000.0, 3);
        assert!(harness.query_by_label("Close tab Tab number 1").is_none());
        harness.get_by_label("Tab number 1").hover();
        harness.run();
        assert_eq!(
            clicked(&mut harness, "Close tab Tab number 1"),
            [Action::Close(1)]
        );
    }

    #[test]
    fn middle_click_closes_a_tab() {
        let mut harness = harness(1000.0, 3);
        harness.state_mut().actions.clear();
        harness
            .get_by_label("Tab number 1")
            .click_button(PointerButton::Middle);
        harness.run();
        assert_eq!(harness.state().actions, [Action::Close(1)]);
    }

    #[test]
    fn no_tabs_draw_no_left_capsule() {
        let harness = harness(1000.0, 0);
        assert!(harness.query_by_label("Back").is_none());
        assert!(harness.query_by_label("New tab").is_none());
        assert!(harness.query_by_label("Close").is_some());
    }

    #[test]
    fn one_tab_has_no_close_button() {
        let mut harness = harness(1000.0, 1);
        harness.get_by_label("Tab number 0").hover();
        harness.run();
        assert!(harness.query_by_label("Close tab Tab number 0").is_none());
        harness.state_mut().actions.clear();
        harness
            .get_by_label("Tab number 0")
            .click_button(PointerButton::Middle);
        harness.run();
        assert!(harness.state().actions.is_empty());
    }

    #[test]
    fn many_tabs_fit_in_the_narrow_bar() {
        for tabs in [4, 8, 20] {
            let harness = harness(760.0, tabs);
            let close = harness.get_by_label("Close").rect();
            let plus = harness.get_by_label("New tab").rect();
            assert!(close.right() <= 760.0, "{tabs} tabs");
            assert!(
                plus.right() + DRAG_GAP <= close.left() - INSET,
                "{tabs} tabs"
            );
            for n in 0..tabs {
                let tab = harness.get_by_label(&format!("Tab number {n}")).rect();
                assert!(tab.width() > 10.0, "{tabs} tabs");
                assert!(tab.right() <= plus.left() + 0.5, "{tabs} tabs");
            }
        }
    }

    #[test]
    fn tabs_share_the_room_between_the_widths() {
        assert_eq!(tab_width(1000.0, 2), TAB_MAX);
        assert_eq!(tab_width(400.0, 4), 100.0);
        assert_eq!(tab_width(300.0, 5), 60.0);
        assert_eq!(tab_width(100.0, 10), 10.0);
        assert_eq!(tab_width(100.0, 0), 0.0);
    }
}
