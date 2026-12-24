//! The rows of Flacora's lists (the queue, a catalog's result, the history, the extensions), as
//! the rows of RustMusic's own lists: a cover, two lines of text, a button and a "more" menu.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::Duration;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Id, Label, Layout, Margin, Popup, Rect, Response,
    RichText, Role, ScrollArea, Sense, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use flacora::app::{App, ConfirmAction, QueueFilter};
use flacora::catalog::{Item, Kind as CatalogKind, ResultPage};
use flacora::extension_updates::{self, CheckState};
use flacora::jobs::{Job, Status};
use flacora::library::Entry;
use flacora::store::{ExtensionStatus, Installed};

use super::parts::{note, plural, setting_row};
use super::{Actions, CoverRef, Covers};
use crate::covers::Cover;
use crate::layout;
use crate::pages::row_at;
use crate::theme::{Palette, Weight, font};
use crate::widgets::{self, Icon, IconLook};

/// Height of a row of the queue, a catalog, the history or the extensions: a cover and two
/// lines of text.
const ROW_HEIGHT: f32 = 60.0;
/// Side of the cover of a row.
const ART: f32 = 44.0;
/// Where the text of a row with a cover starts, from the row's left end.
const TEXT_INSET: f32 = 60.0;
/// The same for a row with a dot in place of a cover.
const DOT_TEXT_INSET: f32 = 36.0;
/// The room of the two buttons that confirm removing an extension, at the right of its row.
const REMOVE_ROOM: f32 = 236.0;
/// Side of an icon button of a row, and the distance from one to the next.
const ROW_BUTTON: f32 = 28.0;
const ROW_BUTTON_PITCH: f32 = 34.0;

/// What is at the left of a row.
#[derive(Clone, Copy)]
enum Art {
    Cover(Cover),
    /// A small disc in a colour: the state of an extension.
    Dot(Color32),
}

/// One line of a row's menu.
enum MenuLine<T> {
    Item(Cow<'static, str>, T),
    Separator,
    /// A small grey heading over the items after it.
    Caption(&'static str),
}

fn item<T>(text: &'static str, action: T) -> MenuLine<T> {
    MenuLine::Item(Cow::Borrowed(text), action)
}

/// Shows the lines of a menu; returns the action of the item clicked.
fn show_menu<T: Copy>(ui: &mut Ui, lines: &[MenuLine<T>]) -> Option<T> {
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut picked = None;
    for line in lines {
        match line {
            MenuLine::Item(text, action) => {
                if widgets::menu_item(ui, text).clicked() {
                    picked = Some(*action);
                }
            }
            MenuLine::Separator => widgets::menu_separator(ui),
            MenuLine::Caption(text) => widgets::menu_caption(ui, text),
        }
    }
    picked
}

/// A row of one of Flacora's lists, as the rows of RustMusic's own: a cover, a title over a
/// grey detail, a short note at the right, then an icon button for what the row is mostly
/// there for and a "more" button whose menu also opens with a right click.
struct Row<'a, T> {
    id: Id,
    art: Art,
    title: &'a str,
    /// After the title, in the accent colour.
    tag: Option<&'a str>,
    detail: &'a str,
    detail_colour: Color32,
    note: &'a str,
    note_colour: Color32,
    selected: bool,
    /// Whether one click on the row does something.
    acts_on_click: bool,
    /// The icon, the name and the action of the button before "more".
    main: Option<(Icon, &'a str, T)>,
    /// The lines of the menu, asked for when it opens.
    menu: Option<&'a dyn Fn() -> Vec<MenuLine<T>>>,
    /// A running job: how far it is (`None` inside when it gives no figure), shown where the
    /// hairline is.
    progress: Option<Option<f32>>,
    /// Room kept free at the right end, for what the caller puts there.
    reserve: f32,
}

impl<'a, T> Row<'a, T> {
    fn new(id: Id, title: &'a str, palette: &Palette) -> Self {
        Self {
            id,
            art: Art::Cover(Cover::Missing),
            title,
            tag: None,
            detail: "",
            detail_colour: palette.weak_text,
            note: "",
            note_colour: palette.weak_text,
            selected: false,
            acts_on_click: false,
            main: None,
            menu: None,
            progress: None,
            reserve: 0.0,
        }
    }
}

/// What happened to a row in this frame.
struct RowOutcome<T> {
    clicked: bool,
    double_clicked: bool,
    /// What its main button or its menu asks for.
    action: Option<T>,
}

/// Rows follow each other with no space between them: the hairlines separate them.
pub(super) fn rows(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui);
    });
}

/// Takes the room of a row. `None` when the row is out of view: nothing of it is made then
/// (its texts, its cover, its buttons), which keeps a long list as cheap as what shows of it.
fn row_room(ui: &mut Ui) -> Option<Rect> {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, ROW_HEIGHT), Sense::hover());
    ui.is_rect_visible(rect).then_some(rect)
}

/// An icon button of a row, `*right` being its right side; moves `*right` to where the next
/// one ends. Its id is the row's own, so it stays the same while the list scrolls.
fn row_button(ui: &Ui, row: Rect, right: &mut f32, id: Id, label: &str) -> Response {
    let rect = Rect::from_center_size(
        pos2(*right - ROW_BUTTON / 2.0, row.center().y),
        Vec2::splat(ROW_BUTTON),
    );
    *right -= ROW_BUTTON_PITCH;
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    widgets::hand_on_hover(&response);
    response
}

/// Draws a row in `rect` (from [`row_room`]) and handles its clicks, its buttons and its menu.
fn list_row<T: Copy>(ui: &Ui, rect: Rect, row: Row<'_, T>) -> RowOutcome<T> {
    let palette = widgets::palette(ui);
    let response = row_at(ui, rect, row.id, row.title, row.selected);
    if row.acts_on_click {
        widgets::hand_on_hover(&response);
    }
    let mut outcome = RowOutcome {
        clicked: response.clicked(),
        double_clicked: response.double_clicked(),
        action: None,
    };

    let mut right = rect.right() - 8.0 - row.reserve;
    let more = row.menu.map(|_| {
        let label = format!("More options for {}", row.title);
        row_button(ui, rect, &mut right, row.id.with("more"), &label).on_hover_text("More")
    });
    let main = row.main.map(|(_, label, _)| {
        row_button(ui, rect, &mut right, row.id.with("main"), label).on_hover_text(label)
    });
    let mut menu_open = false;
    if let (Some(lines), Some(more)) = (row.menu, &more) {
        let menu = |ui: &mut Ui| show_menu(ui, &lines());
        outcome.action = widgets::glass_menu(Popup::menu(more), menu).and_then(|shown| shown.inner);
        if let Some(shown) = widgets::glass_menu(Popup::context_menu(&response), menu) {
            outcome.action = outcome.action.or(shown.inner);
        }
        menu_open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(more))
            || Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));
    }
    if let (Some((_, _, action)), Some(main)) = (row.main, &main)
        && main.clicked()
    {
        outcome.action = Some(action);
    }

    let painter = ui.painter();
    // The row keeps its fill while the pointer is on one of its buttons or its menu is open.
    let on_button = [&more, &main]
        .into_iter()
        .flatten()
        .any(|button| button.hovered());
    if !row.selected && !response.hovered() && (on_button || menu_open) {
        painter.rect_filled(rect, CornerRadius::same(8), palette.hover);
    }
    let lit = row.selected || response.hovered() || on_button || menu_open;

    let text_left = match row.art {
        Art::Cover(cover) => {
            let art = Rect::from_min_size(
                pos2(rect.left() + 4.0, rect.center().y - ART / 2.0),
                Vec2::splat(ART),
            );
            widgets::paint_cover(ui, art, cover, 6);
            rect.left() + TEXT_INSET
        }
        Art::Dot(colour) => {
            painter.circle_filled(pos2(rect.left() + 18.0, rect.center().y), 4.5, colour);
            rect.left() + DOT_TEXT_INSET
        }
    };
    match row.progress {
        Some(progress) => paint_progress(ui, rect, text_left - rect.left(), progress),
        None if !lit => widgets::row_hairline(painter, rect, text_left - rect.left(), &palette),
        None => {}
    }
    if let Some(more) = &more {
        widgets::paint_icon_button(ui, more.rect, more, Icon::More, 0.64, IconLook::Plain);
    }
    if let (Some((icon, ..)), Some(main)) = (row.main, &main) {
        widgets::paint_icon_button(ui, main.rect, main, icon, 0.56, IconLook::Plain);
    }

    // The texts: the note at the right, the title and the detail in the room it leaves.
    let text_right = right - 4.0;
    let mut room = (text_right - text_left).max(0.0);
    let small = font(Weight::Regular, 13.0);
    if !row.note.is_empty() {
        let galley = widgets::one_line(
            painter,
            row.note,
            small.clone(),
            row.note_colour,
            room * 0.45,
        );
        let size = galley.size();
        let at = pos2(text_right - size.x, rect.center().y - size.y / 2.0);
        // A note that does not fit (a long error) is read in full under the pointer.
        text_node(
            ui,
            Rect::from_min_size(at, size),
            row.id.with("note"),
            row.note,
            galley.elided,
        );
        painter.galley(at, galley, row.note_colour);
        room = (room - size.x - 18.0).max(0.0);
    }
    let tag = row.tag.map(|tag| {
        widgets::one_line(
            painter,
            tag,
            font(Weight::Medium, 12.0),
            palette.accent_text,
            room * 0.5,
        )
    });
    let tag_room = tag.as_ref().map_or(0.0, |tag| tag.size().x + 10.0);
    let title = widgets::one_line(
        painter,
        row.title,
        font(Weight::Regular, 14.5),
        palette.text,
        room - tag_room,
    );
    let detail = (!row.detail.is_empty())
        .then(|| widgets::one_line(painter, row.detail, small, row.detail_colour, room));
    let height = title.size().y + detail.as_ref().map_or(0.0, |detail| detail.size().y + 2.0);
    let top = rect.center().y - height / 2.0;
    if let Some(tag) = tag {
        let at = pos2(
            text_left + title.size().x + 10.0,
            top + title.size().y - tag.size().y - 1.0,
        );
        painter.galley(at, tag, palette.accent_text);
    }
    let below = top + title.size().y + 2.0;
    painter.galley(pos2(text_left, top), title, palette.text);
    if let Some(detail) = detail {
        let at = pos2(text_left, below);
        text_node(
            ui,
            Rect::from_min_size(at, detail.size()),
            row.id.with("detail"),
            row.detail,
            detail.elided,
        );
        painter.galley(at, detail, row.detail_colour);
    }
    outcome
}

/// Gives a painted line of a row its place in the accessibility tree (screen readers, tests).
/// One that was `cut` to fit is read in full under the pointer.
fn text_node(ui: &Ui, rect: Rect, id: Id, text: &str, cut: bool) {
    let node = ui.interact(rect, id, Sense::hover());
    node.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    if cut {
        node.on_hover_text(text);
    }
}

/// The progress of a running job along the bottom of its row, where the hairline is: the part
/// done in the accent colour. While the job gives no figure, a short stretch moves along it.
fn paint_progress(ui: &Ui, rect: Rect, inset: f32, progress: Option<f32>) {
    let palette = widgets::palette(ui);
    let (start, end) = layout::hairline_span(rect.left(), rect.right(), inset);
    let line = |from: f32, to: f32| {
        Rect::from_min_max(
            pos2(start + (end - start) * from, rect.bottom() - 2.0),
            pos2(start + (end - start) * to, rect.bottom()),
        )
    };
    let painter = ui.painter();
    painter.rect_filled(line(0.0, 1.0), CornerRadius::same(1), palette.raised2);
    let (from, to) = match progress {
        Some(done) => (0.0, done.clamp(0.0, 1.0)),
        None => {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
            let at = (ui.input(|input| input.time) * 0.7).fract() as f32 * 1.3;
            ((at - 0.3).max(0.0), at.min(1.0))
        }
    };
    painter.rect_filled(line(from, to), CornerRadius::same(1), palette.accent);
}

/// What a row shows under it once opened (a log, a file's details, an extension's options): a
/// raised, rounded block under the row's text, `inset` from the row's left end.
fn detail_block(ui: &mut Ui, inset: f32, add: impl FnOnce(&mut Ui)) {
    let palette = widgets::palette(ui);
    Frame::new()
        .outer_margin(Margin {
            left: inset as i8,
            right: 8,
            top: 2,
            bottom: 12,
        })
        .fill(palette.raised)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            add(ui);
        });
}

// ----- The queue -----

pub(super) const QUEUE_FILTERS: [(QueueFilter, &str); 5] = [
    (QueueFilter::All, "All"),
    (QueueFilter::Active, "Active"),
    (QueueFilter::Choosing, "Choosing"),
    (QueueFilter::Failed, "Failed"),
    (QueueFilter::Done, "Done"),
];

pub(super) fn in_filter(filter: QueueFilter, job: &Job) -> bool {
    match filter {
        QueueFilter::All => true,
        QueueFilter::Active => matches!(job.status, Status::Queued | Status::Running),
        QueueFilter::Choosing => job.status == Status::Choosing,
        QueueFilter::Failed => matches!(job.status, Status::Failed(_) | Status::Cancelled),
        QueueFilter::Done => job.status == Status::Done,
    }
}

#[derive(Clone, Copy)]
enum JobAction {
    Play,
    Reveal,
    MoveToTop,
    Retry,
    ToggleLog,
    Cancel,
    Remove,
}

fn job_menu(job: &Job) -> Vec<MenuLine<JobAction>> {
    let mut lines = Vec::new();
    if job.main_file().is_some() {
        lines.push(item("Play", JobAction::Play));
        lines.push(item("Show in Folder", JobAction::Reveal));
    }
    if job.status == Status::Queued {
        lines.push(item("Move to Top", JobAction::MoveToTop));
    }
    if matches!(job.status, Status::Failed(_) | Status::Cancelled) {
        lines.push(item("Retry", JobAction::Retry));
    }
    let log = if job.show_log { "Hide Log" } else { "Show Log" };
    lines.push(item(log, JobAction::ToggleLog));
    lines.push(MenuLine::Separator);
    if !job.is_finished() {
        lines.push(item("Cancel Download", JobAction::Cancel));
    }
    // The engine only removes a job that does not run.
    if !job.is_running() {
        lines.push(item("Remove from Queue", JobAction::Remove));
    }
    lines
}

/// A job of the queue: its row, then what it shows under it (the services to choose from, its
/// log).
pub(super) fn job_row(
    ui: &mut Ui,
    app: &App,
    covers: &mut Covers,
    job: &Job,
    actions: &mut Actions,
) {
    let palette = widgets::palette(ui);
    let id = job.id;
    if let Some(rect) = row_room(ui) {
        job_row_at(ui, rect, app, covers, job, actions);
    }
    if job.status == Status::Choosing {
        Frame::new()
            .outer_margin(Margin {
                left: TEXT_INSET as i8,
                right: 8,
                top: 6,
                bottom: 12,
            })
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    for (index, choice) in job.choices.iter().enumerate() {
                        let text = format!("{} · {}", choice.service.name, choice.downloader_name);
                        if ui.button(&text).clicked() {
                            actions.app(move |app| app.choose(id, index));
                        }
                    }
                });
            });
    }
    if job.show_log {
        detail_block(ui, TEXT_INSET, |ui| {
            if job.log.is_empty() {
                note(ui, "Nothing in the log yet.", palette.weak_text);
                return;
            }
            ScrollArea::vertical()
                .id_salt(("flacora-log", id))
                .max_height(180.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    let log = RichText::new(job.log.join("\n"))
                        .monospace()
                        .size(12.0)
                        .color(palette.weak_text);
                    ui.add(Label::new(log).wrap());
                });
        });
    }
}

fn job_row_at(
    ui: &Ui,
    rect: Rect,
    app: &App,
    covers: &mut Covers,
    job: &Job,
    actions: &mut Actions,
) {
    let palette = widgets::palette(ui);
    let id = job.id;
    let title = job.title.as_deref().unwrap_or(&job.url);
    let file = job.main_file();
    let detail = [
        job.artist.as_deref(),
        job.service.map(|service| service.name),
        job.quality.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    let stage;
    let (state, state_colour) = match &job.status {
        Status::Queued if app.queue_paused => ("Paused", palette.weak_text),
        Status::Queued if app.is_waiting(job) => ("Trying again soon", palette.weak_text),
        Status::Queued => ("Queued", palette.weak_text),
        Status::Running => {
            let text = job.stage.as_deref().unwrap_or("Downloading…");
            stage = match job.progress {
                Some(done) => format!("{text} · {:.0}%", done.clamp(0.0, 1.0) * 100.0),
                None => text.to_owned(),
            };
            (stage.as_str(), palette.accent_text)
        }
        Status::Choosing => ("Choose a download service", palette.warning),
        Status::Done if job.lookup_file.is_some() => ("Done", palette.weak_text),
        Status::Done => ("Downloaded", palette.weak_text),
        Status::Failed(error) => (error.as_str(), palette.warning),
        Status::Cancelled => ("Cancelled", palette.weak_text),
    };
    // The button before "more": what is most likely wanted of a job in this state.
    let (icon, verb, action) = match job.status {
        Status::Done => (Icon::Play, "Play", JobAction::Play),
        Status::Failed(_) | Status::Cancelled => (Icon::Rescan, "Retry", JobAction::Retry),
        Status::Queued | Status::Running | Status::Choosing => {
            (Icon::Close, "Cancel", JobAction::Cancel)
        }
    };
    let label = format!("{verb} {title}");
    // A finished job with no file (a lookup) has nothing to play.
    let has_main = job.status != Status::Done || file.is_some();
    let menu = || job_menu(job);
    let cover = covers.get(ui.ctx(), app, job.cover.as_deref().map(CoverRef::Cached));
    let outcome = list_row(
        ui,
        rect,
        Row {
            art: Art::Cover(cover),
            detail: if detail.is_empty() {
                &job.extension.manifest.name
            } else {
                &detail
            },
            note: state,
            note_colour: state_colour,
            main: has_main.then_some((icon, label.as_str(), action)),
            menu: Some(&menu),
            progress: job.is_running().then_some(job.progress),
            ..Row::new(Id::unique(("flacora-job", id)), title, &palette)
        },
    );
    let action = match outcome.action {
        // A double click plays what is downloaded, as in RustMusic's own lists.
        None if outcome.double_clicked && job.status == Status::Done => Some(JobAction::Play),
        action => action,
    };
    match action {
        Some(JobAction::Play) => {
            if let Some(file) = file.map(PathBuf::from) {
                actions.push(move |state| state.play_files.push(file));
            }
        }
        Some(JobAction::Reveal) => {
            if let Some(file) = file.map(str::to_owned) {
                actions.app(move |app| app.reveal(&file));
            }
        }
        Some(JobAction::MoveToTop) => actions.app(move |app| app.move_job_to_top(id)),
        Some(JobAction::Retry) => actions.app(move |app| app.retry_job(id)),
        Some(JobAction::ToggleLog) => actions.app(move |app| app.toggle_log(id)),
        Some(JobAction::Cancel) => actions.app(move |app| app.cancel_job(id)),
        Some(JobAction::Remove) => actions.app(move |app| app.remove_job(id)),
        None => {}
    }
}

// ----- The catalog -----

/// The kinds of things a catalog lists, in the order of their filter.
pub(super) const CATALOG_KINDS: [CatalogKind; 4] = [
    CatalogKind::Track,
    CatalogKind::Album,
    CatalogKind::Playlist,
    CatalogKind::Artist,
];

/// The rows of a catalog's result, of one `kind` when there is one: under the headings of its
/// sections when it has some (a home feed), then what is in none of them.
pub(super) fn catalog_rows(
    ui: &mut Ui,
    app: &App,
    covers: &mut Covers,
    result: &ResultPage,
    kind: Option<CatalogKind>,
    actions: &mut Actions,
) {
    let shown = |item: &Item| kind.is_none_or(|kind| item.kind == kind);
    if result.sections.is_empty() {
        for item in result.items.iter().filter(|item| shown(item)) {
            catalog_row(ui, app, covers, 0, item, actions);
        }
        return;
    }
    let by_address: HashMap<&str, &Item> = result
        .items
        .iter()
        .map(|item| (item.url.as_str(), item))
        .collect();
    let mut placed = BTreeSet::new();
    let mut first = true;
    // An item can be in two sections: the section is part of its row's id.
    for (index, section) in result.sections.iter().enumerate() {
        let items: Vec<&Item> = section
            .urls
            .iter()
            .filter_map(|address| by_address.get(address.as_str()).copied())
            .collect();
        placed.extend(items.iter().map(|item| item.url.as_str()));
        // A section with nothing of the kind shown is left out, heading included.
        if !items.iter().any(|item| shown(item)) {
            continue;
        }
        ui.add_space(if first { 4.0 } else { 20.0 });
        first = false;
        widgets::section_heading(ui, &section.title, None);
        ui.add_space(4.0);
        for item in items.into_iter().filter(|item| shown(item)) {
            catalog_row(ui, app, covers, index + 1, item, actions);
        }
    }
    let mut rest = result
        .items
        .iter()
        .filter(|item| !placed.contains(item.url.as_str()) && shown(item))
        .peekable();
    if rest.peek().is_some() && !first {
        ui.add_space(20.0);
    }
    for item in rest {
        catalog_row(ui, app, covers, 0, item, actions);
    }
}

#[derive(Clone, Copy)]
enum CatalogAction {
    /// Downloads the track of the row.
    Download,
    /// Downloads every track of the album or playlist of the row.
    DownloadAll,
}

/// A track is selected by a click and downloaded at once by its button. Anything else is
/// opened by a click; the button of an album or a playlist downloads all of its tracks.
fn catalog_row(
    ui: &mut Ui,
    app: &App,
    covers: &mut Covers,
    section: usize,
    item: &Item,
    actions: &mut Actions,
) {
    let Some(rect) = row_room(ui) else {
        return;
    };
    let palette = widgets::palette(ui);
    let track = item.kind == CatalogKind::Track;
    let selected = track && app.catalog.selected.contains(&item.url);
    let detail = if item.detail.is_empty() {
        Cow::Borrowed(item.kind.label())
    } else {
        Cow::Owned(format!("{} · {}", item.kind.label(), item.detail))
    };
    let (label, action) = match item.kind {
        CatalogKind::Track => (
            format!("Download {} now", item.title),
            Some(CatalogAction::Download),
        ),
        CatalogKind::Album | CatalogKind::Playlist => (
            format!("Download all of {}", item.title),
            Some(CatalogAction::DownloadAll),
        ),
        CatalogKind::Artist => (String::new(), None),
    };
    let cover = covers.get(
        ui.ctx(),
        app,
        item.artwork.as_deref().map(CoverRef::Catalog),
    );
    let outcome = list_row(
        ui,
        rect,
        Row {
            art: Art::Cover(cover),
            detail: &detail,
            note: if selected { "Selected" } else { "" },
            note_colour: palette.accent_text,
            selected,
            acts_on_click: true,
            main: action.map(|action| (Icon::Download, label.as_str(), action)),
            // The arrow of something that opens.
            reserve: if track { 0.0 } else { 26.0 },
            ..Row::new(
                Id::unique(("flacora-catalog", section, &item.url)),
                &item.title,
                &palette,
            )
        },
    );
    if !track {
        let arrow = Rect::from_center_size(
            pos2(rect.right() - 20.0, rect.center().y),
            Vec2::splat(13.0),
        );
        widgets::paint_icon(ui.painter(), arrow, Icon::Chevron, palette.weak_text);
    }
    let address = || item.url.clone();
    match outcome.action {
        Some(CatalogAction::Download) => {
            let (address, title) = (address(), item.title.clone());
            actions.app(move |app| app.quick_queue_catalog_track(address, title));
        }
        Some(CatalogAction::DownloadAll) => {
            let (address, title) = (address(), item.title.clone());
            actions.push(move |state| state.download_collection(address, title));
        }
        None if outcome.clicked && track => {
            let address = address();
            actions.app(move |app| {
                if !app.catalog.selected.remove(&address) {
                    app.catalog.selected.insert(address);
                }
            });
        }
        None if outcome.clicked => {
            let address = address();
            // Opening something else gives up an album that was being listed to download it.
            actions.push(move |state| {
                state.collecting = None;
                state.app.open_catalog(address, true);
            });
        }
        None => {}
    }
}

// ----- The history -----

/// The ways to sort the history, in the order of [`LibrarySort::ALL`].
pub(super) const SORTS: [&str; 3] = ["Newest First", "By Title", "By Artist"];

#[derive(Clone, Copy)]
enum EntryAction {
    Play,
    Reveal,
    Inspect,
    DownloadAgain,
    /// Looks the track up with the lookup extension at this place.
    LookUp(usize),
    Remove,
}

fn entry_menu(
    entry: &Entry,
    inspected: bool,
    lookups: &[&Installed],
) -> Vec<MenuLine<EntryAction>> {
    let mut lines = Vec::new();
    let file = entry.main_file();
    if file.is_some() {
        lines.push(item("Play", EntryAction::Play));
        lines.push(item("Show in Folder", EntryAction::Reveal));
    }
    let flac = entry.flac_file();
    if flac.is_some() && flac == file {
        let text = if inspected {
            "Hide File Details"
        } else {
            "Show File Details"
        };
        lines.push(item(text, EntryAction::Inspect));
    }
    if !entry.url.trim().is_empty() {
        lines.push(item("Download Again", EntryAction::DownloadAgain));
    }
    if flac.is_some() && !lookups.is_empty() {
        lines.push(MenuLine::Separator);
        lines.push(MenuLine::Caption("Metadata and Lyrics"));
        for (index, extension) in lookups.iter().enumerate() {
            lines.push(MenuLine::Item(
                Cow::Owned(extension.manifest.name.clone()),
                EntryAction::LookUp(index),
            ));
        }
    }
    if !lines.is_empty() {
        lines.push(MenuLine::Separator);
    }
    lines.push(item("Remove from History", EntryAction::Remove));
    lines
}

/// What the history's rows share: the lookup extensions, and the time (in seconds since 1970)
/// their ages are counted from.
pub(super) struct HistoryView<'a> {
    pub(super) lookups: Vec<&'a Installed>,
    pub(super) now: u64,
}

/// A download of the history, at `index` in it: its row, then the details of its file when
/// they are open.
pub(super) fn library_row(
    ui: &mut Ui,
    app: &App,
    covers: &mut Covers,
    view: &HistoryView<'_>,
    index: usize,
    entry: &Entry,
    actions: &mut Actions,
) {
    let file = entry.main_file();
    let inspected = file.is_some()
        && app
            .track_inspector
            .as_ref()
            .is_some_and(|(date, open)| *date == entry.date && Some(open.as_str()) == file);
    if let Some(rect) = row_room(ui) {
        let palette = widgets::palette(ui);
        let title = if entry.title.is_empty() {
            "Untitled"
        } else {
            &entry.title
        };
        let detail = join([&entry.artist, &entry.album]);
        let age = date_label(view.now.saturating_sub(entry.date));
        let (state, state_colour) = if app.entry_is_missing(entry) {
            ("Missing file".to_owned(), palette.warning)
        } else {
            (
                join([&entry.service, &entry.quality, &age]),
                palette.weak_text,
            )
        };
        let play = format!("Play {title}");
        let menu = || entry_menu(entry, inspected, &view.lookups);
        let cover = covers.get(ui.ctx(), app, entry.cover.as_deref().map(CoverRef::Cached));
        let outcome = list_row(
            ui,
            rect,
            Row {
                art: Art::Cover(cover),
                detail: &detail,
                note: &state,
                note_colour: state_colour,
                main: file.map(|_| (Icon::Play, play.as_str(), EntryAction::Play)),
                menu: Some(&menu),
                ..Row::new(Id::unique(("flacora-entry", index)), title, &palette)
            },
        );
        let action = match outcome.action {
            None if outcome.double_clicked => Some(EntryAction::Play),
            action => action,
        };
        match action {
            Some(EntryAction::Play) => {
                if let Some(file) = file.map(PathBuf::from) {
                    actions.push(move |state| state.play_files.push(file));
                }
            }
            Some(EntryAction::Reveal) => {
                if let Some(file) = file.map(str::to_owned) {
                    actions.app(move |app| app.reveal(&file));
                }
            }
            Some(EntryAction::Inspect) => {
                if let Some(file) = file.map(str::to_owned) {
                    let date = entry.date;
                    actions.app(move |app| app.toggle_track_inspector(date, file));
                }
            }
            Some(EntryAction::DownloadAgain) => {
                actions.app(move |app| app.redownload_entry(index));
            }
            Some(EntryAction::LookUp(at)) => {
                if let Some(extension) = view.lookups.get(at) {
                    let extension = extension.manifest.id.clone();
                    actions.app(move |app| app.enqueue_lookup(index, &extension));
                }
            }
            Some(EntryAction::Remove) => actions.app(move |app| app.remove_entry(index)),
            None => {}
        }
    }
    if inspected && let Some(file) = file {
        detail_block(ui, TEXT_INSET, |ui| file_details(ui, app, file));
    }
}

/// What Flacora read from a file: its size and format, then its tags.
fn file_details(ui: &mut Ui, app: &App, file: &str) {
    let palette = widgets::palette(ui);
    match app.track_specs.get(file) {
        None => {
            ui.spinner();
        }
        Some(None) => note(ui, "Could not inspect this file.", palette.warning),
        Some(Some(specs)) => {
            let mut technical = vec![format!("{:.1} MB", specs.size_bytes as f64 / 1_048_576.0)];
            technical.extend(specs.sample_rate.map(sample_rate_label));
            technical.extend(specs.bits_per_sample.map(|bits| format!("{bits}-bit")));
            technical.extend(
                specs
                    .channels
                    .map(|channels| plural(channels.into(), "channel", "channels")),
            );
            ui.label(RichText::new(technical.join(" · ")).font(font(Weight::Medium, 13.5)));
            egui::Grid::new(("flacora-tags", file))
                .num_columns(2)
                .min_row_height(0.0)
                .spacing(vec2(18.0, 5.0))
                .show(ui, |ui| {
                    for (label, value) in &specs.tags {
                        ui.label(RichText::new(label).size(13.0).color(palette.weak_text));
                        ui.add(Label::new(RichText::new(value).size(13.0)).wrap());
                        ui.end_row();
                    }
                });
        }
    }
}

/// A sample rate as people write it: "44.1 kHz", "96 kHz".
fn sample_rate_label(rate: u32) -> String {
    if rate.is_multiple_of(1_000) {
        format!("{} kHz", rate / 1_000)
    } else {
        format!("{:.1} kHz", f64::from(rate) / 1_000.0)
    }
}

/// The non-empty `parts`, with a dot between them.
fn join<const N: usize>(parts: [&String; N]) -> String {
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" · ")
}

/// How long ago something was, from its age in seconds.
fn date_label(age: u64) -> String {
    match age {
        0..60 => "Just now".to_owned(),
        60..3_600 => format!("{} min ago", age / 60),
        3_600..86_400 => format!("{} h ago", age / 3_600),
        _ => format!("{} d ago", age / 86_400),
    }
}

// ----- The extensions -----

#[derive(Clone, Copy)]
enum ExtensionAction {
    Check,
    Options,
    DataFolder,
    Remove,
}

/// What the check for new versions of the extensions found, under the buttons.
pub(super) fn update_summary(app: &App, palette: &Palette) -> Option<(String, Color32)> {
    match app.extension_update_check {
        CheckState::Idle => None,
        CheckState::Checking => Some(("Checking for new versions…".to_owned(), palette.weak_text)),
        CheckState::Failed => Some((
            app.extension_update_error
                .clone()
                .unwrap_or_else(|| "Could not check for new versions.".to_owned()),
            palette.warning,
        )),
        CheckState::Ready => {
            let updates = app
                .installed
                .iter()
                .filter(|extension| new_version(app, extension).is_some())
                .count();
            (updates > 0).then(|| {
                let text = if updates == 1 {
                    "1 extension has a new version. Install its new package to update it."
                        .to_owned()
                } else {
                    format!(
                        "{updates} extensions have a new version. Install their new packages \
                         to update them."
                    )
                };
                (text, palette.accent_text)
            })
        }
    }
}

/// The newer version of an extension that the version feed knows of.
fn new_version(app: &App, extension: &Installed) -> Option<String> {
    let manifest = &extension.manifest;
    extension_updates::newer(&app.extension_versions, &manifest.id, &manifest.version)
        .map(|version| format!("v{version} available"))
}

/// An extension: its row, then its options when they are open.
pub(super) fn extension_row(ui: &mut Ui, app: &App, extension: &Installed, actions: &mut Actions) {
    let manifest = &extension.manifest;
    let id = &manifest.id;
    let open = !manifest.options.is_empty() && app.extension_settings.as_deref() == Some(id);
    if let Some(rect) = row_room(ui) {
        extension_row_at(ui, rect, app, extension, open, actions);
    }
    if open {
        detail_block(ui, DOT_TEXT_INSET, |ui| {
            // Two extensions can name an option the same: the extension is part of the id.
            ui.push_id(id, |ui| {
                for option in &manifest.options {
                    setting_row(ui, &option.label, |ui| {
                        let labels: Vec<&str> = option
                            .choices
                            .iter()
                            .map(|choice| choice.label.as_str())
                            .collect();
                        let chosen = app.pick_index(id, option);
                        if let Some(picked) = widgets::dropdown(ui, &option.label, &labels, chosen)
                        {
                            let (id, key) = (id.clone(), option.key.clone());
                            actions.app(move |app| app.set_pick(&id, &key, picked));
                        }
                    });
                }
            });
        });
    }
}

fn extension_row_at(
    ui: &mut Ui,
    rect: Rect,
    app: &App,
    extension: &Installed,
    open: bool,
    actions: &mut Actions,
) {
    let palette = widgets::palette(ui);
    let manifest = &extension.manifest;
    let id = &manifest.id;
    let status = app.extension_status.get(id);
    let (state, colour) = if app.removing.contains(id) {
        ("Removing…", palette.weak_text)
    } else if app.is_checking(id) {
        ("Checking…", palette.weak_text)
    } else {
        match status {
            Some(ExtensionStatus::Online | ExtensionStatus::Services(_)) => {
                ("Online", palette.positive)
            }
            Some(ExtensionStatus::Degraded) => ("Degraded", palette.warning),
            Some(ExtensionStatus::Offline(_)) => ("Offline", palette.warning),
            Some(ExtensionStatus::Unknown(_)) => ("Status unknown", palette.warning),
            None => ("Not checked", palette.faint_text),
        }
    };
    // Why it does not work, when it said so; otherwise what it is.
    let problem = match status {
        Some(ExtensionStatus::Offline(reason) | ExtensionStatus::Unknown(reason))
            if !reason.is_empty() =>
        {
            Some(reason.as_str())
        }
        _ => None,
    };
    let version = format!("v{}", manifest.version);
    let services = app.services_of(id, &manifest.services).join(", ");
    let about = [
        manifest.kind.label(),
        version.as_str(),
        manifest.description.as_str(),
        services.as_str(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    let confirming =
        app.confirm_action.as_ref() == Some(&ConfirmAction::RemoveExtension(id.clone()));
    let has_options = !manifest.options.is_empty();
    let menu = || {
        let mut lines = vec![item("Check Status", ExtensionAction::Check)];
        if has_options {
            let text = if open { "Hide Options" } else { "Show Options" };
            lines.push(item(text, ExtensionAction::Options));
        }
        lines.push(item("Open Data Folder", ExtensionAction::DataFolder));
        lines.push(MenuLine::Separator);
        lines.push(item("Remove…", ExtensionAction::Remove));
        lines
    };
    let tag = new_version(app, extension);
    let outcome = list_row(
        ui,
        rect,
        Row {
            art: Art::Dot(colour),
            tag: tag.as_deref(),
            detail: problem.unwrap_or(&about),
            detail_colour: if problem.is_some() {
                palette.warning
            } else {
                palette.weak_text
            },
            note: if confirming { "" } else { state },
            note_colour: colour,
            // Removing is confirmed where the menu was.
            menu: (!confirming).then_some(&menu as &dyn Fn() -> Vec<MenuLine<ExtensionAction>>),
            reserve: if confirming { REMOVE_ROOM } else { 0.0 },
            ..Row::new(
                Id::unique(("flacora-extension", id)),
                &manifest.name,
                &palette,
            )
        },
    );
    match outcome.action {
        Some(ExtensionAction::Check) => {
            let id = id.clone();
            actions.app(move |app| app.check_extension(&id));
        }
        Some(ExtensionAction::Options) => {
            let id = id.clone();
            actions.app(move |app| {
                app.extension_settings =
                    (app.extension_settings.as_deref() != Some(id.as_str())).then_some(id);
            });
        }
        Some(ExtensionAction::DataFolder) => {
            let id = id.clone();
            actions.app(move |app| app.open_extension_data(&id));
        }
        Some(ExtensionAction::Remove) => {
            let id = id.clone();
            actions.app(move |app| app.confirm_action = Some(ConfirmAction::RemoveExtension(id)));
        }
        None => {}
    }
    if confirming {
        let room = Rect::from_min_max(pos2(rect.right() - REMOVE_ROOM - 8.0, rect.top()), rect.max);
        ui.scope_builder(
            egui::UiBuilder::new()
                .id_salt(("flacora-remove", id))
                .max_rect(room.shrink2(vec2(8.0, 0.0)))
                .layout(Layout::right_to_left(Align::Center)),
            |ui| {
                if widgets::accent_button(ui, "Remove").clicked() {
                    let id = id.clone();
                    actions.app(move |app| app.remove(&id));
                }
                if ui.button("Cancel").clicked() {
                    actions.app(|app| app.confirm_action = None);
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_and_sample_rates_read_as_people_say_them() {
        assert_eq!(date_label(12), "Just now");
        assert_eq!(date_label(60), "1 min ago");
        assert_eq!(date_label(7_300), "2 h ago");
        assert_eq!(date_label(200_000), "2 d ago");
        assert_eq!(sample_rate_label(44_100), "44.1 kHz");
        assert_eq!(sample_rate_label(96_000), "96 kHz");
    }

    #[test]
    fn new_versions_of_extensions_are_announced() {
        let extension = |id: &str, version: &str| Installed {
            manifest: serde_json::from_value(serde_json::json!({
                "id": id, "name": id, "version": version, "executable": {}, "args": []
            }))
            .unwrap(),
            dir: PathBuf::new(),
        };
        // An engine that is not connected: nothing is loaded and nothing goes online.
        let mut app = App::default();
        app.installed = vec![extension("lucida", "1.0.4"), extension("lrclib", "1.0.1")];
        let palette = Palette::DARK;
        assert!(update_summary(&app, &palette).is_none());

        app.extension_update_check = CheckState::Ready;
        app.extension_versions = extension_updates::parse(
            br#"{"schema_version": 1, "extensions": {
                "lucida": {"version": "1.0.5"}, "lrclib": {"version": "1.0.1"}}}"#,
        )
        .unwrap();
        let newer = |id: &str| {
            let found = app
                .installed
                .iter()
                .find(|extension| extension.manifest.id == id);
            found.and_then(|extension| new_version(&app, extension))
        };
        assert_eq!(newer("lucida").as_deref(), Some("v1.0.5 available"));
        assert_eq!(newer("lrclib"), None);
        let (text, colour) = update_summary(&app, &palette).unwrap();
        assert!(text.starts_with("1 extension has a new version."), "{text}");
        assert_eq!(colour, palette.accent_text);

        app.extension_update_check = CheckState::Failed;
        app.extension_update_error = Some("Could not reach the extension version feed.".into());
        let (text, colour) = update_summary(&app, &palette).unwrap();
        assert_eq!(text, "Could not reach the extension version feed.");
        assert_eq!(colour, palette.warning);
    }

    #[test]
    fn empty_parts_are_left_out() {
        let (tidal, none, quality) = ("Tidal".to_owned(), String::new(), "24-bit".to_owned());
        assert_eq!(join([&tidal, &none, &quality]), "Tidal · 24-bit");
        assert_eq!(join([&none, &none]), "");
    }
}
