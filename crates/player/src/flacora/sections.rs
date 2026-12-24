//! The sections of Flacora's page (the downloads and their queue, the catalogs, the history,
//! the extensions, the settings) and its notices.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Align2, Id, Key, Label, Layout, Modifiers, RichText, Role, Sense, Ui, WidgetInfo,
    vec2,
};
use flacora::app::{App, ConfirmAction, LibrarySort, NotificationKind};
use flacora::catalog::Kind as CatalogKind;
use flacora::extension_updates::CheckState;
use flacora::jobs::{Job, Status};
use flacora::output::{Filename, Folders, Layout as OutputLayout};
use flacora::services;
use flacora::store;

use super::parts::{badge, empty_state, intro, note, path_label, plural, setting_row};
use super::rows::{
    CATALOG_KINDS, HistoryView, QUEUE_FILTERS, SORTS, catalog_rows, extension_row, in_filter,
    job_row, library_row, rows, update_summary,
};
use super::{Actions, FlacoraState, Section, Wanted};
use crate::bar::PILL_SPACE;
use crate::pages::{BOTTOM_ROOM, group_hairline, notice_frame, settings_group};
use crate::theme::{Palette, Weight, font};
use crate::widgets::{self, Icon, IconLook};

/// The widest a text field gets (as the search page's).
const FIELD_MAX: f32 = 720.0;
/// Above the queue when no extension could get a track through.
const VPN_HINT: &str =
    "Downloads failing? If you use a VPN, try without it: many music sites turn VPNs away.";
/// The widest the settings get (as RustMusic's own).
const SETTINGS_WIDTH: f32 = 680.0;
/// The page's width from which the buttons of the queue fit beside its heading.
const QUEUE_BUTTONS_BESIDE: f32 = 700.0;

/// What is in the queue, for the buttons over it.
struct QueueState {
    /// The jobs waiting, running or asking for a service.
    active: usize,
    queued: bool,
    failed: bool,
    finished: bool,
}

impl QueueState {
    fn has_buttons(&self) -> bool {
        self.queued || self.failed || self.finished || self.active > 1
    }
}

/// The buttons over the queue, from the right. Cancelling every download asks first, in their
/// place.
fn queue_buttons(ui: &mut Ui, app: &mut App, state: &QueueState) {
    if app.confirm_action == Some(ConfirmAction::CancelAll) {
        if widgets::accent_button(ui, "Cancel All").clicked() {
            app.cancel_all_jobs();
            app.confirm_action = None;
        }
        if ui.button("Keep Downloading").clicked() {
            app.confirm_action = None;
        }
        return;
    }
    if state.finished && ui.button("Clear Finished").clicked() {
        app.clear_finished();
    }
    if state.failed && ui.button("Retry Failed").clicked() {
        app.retry_failed_jobs();
    }
    if state.active > 1 && ui.button("Cancel All…").clicked() {
        app.confirm_action = Some(ConfirmAction::CancelAll);
    }
    let pause = if app.queue_paused {
        "Resume Queue"
    } else {
        "Pause Queue"
    };
    if state.queued && ui.button(pause).clicked() {
        app.toggle_queue_pause();
    }
}

impl FlacoraState {
    /// The tabs of the sections, above the scrolling part of the page.
    pub(super) fn tabs(&mut self, ui: &mut Ui) {
        let options = Section::ALL.map(|section| (section, section.label()));
        if let Some(section) = widgets::segmented(ui, &options, self.section()) {
            self.select(section);
        }
    }

    /// Draws the section shown, then does what its clicks asked for. `music_folder` is
    /// RustMusic's.
    pub(super) fn show(&mut self, ui: &mut Ui, music_folder: Option<&Path>) {
        // The settings are a column as narrow as RustMusic's own; the lists take the page.
        if self.section() == Section::Settings {
            ui.set_max_width(SETTINGS_WIDTH);
        } else {
            ui.set_width(ui.available_width());
        }
        let mut actions = Actions::default();
        match self.section() {
            Section::Downloads => self.downloads(ui, &mut actions),
            Section::Catalog => self.catalog(ui, &mut actions),
            Section::Library => self.library(ui, &mut actions),
            Section::Extensions => self.extensions(ui, &mut actions),
            Section::Settings => self.settings(ui, music_folder),
        }
        ui.add_space(BOTTOM_ROOM);
        for wanted in self.covers.wanted.drain(..) {
            match wanted {
                Wanted::Cached(path) => self.app.request_history_cover(&path),
                Wanted::Catalog(url) => self.app.request_catalog_artwork(&url),
            }
        }
        for action in actions.0 {
            action(self);
        }
    }

    // ----- Downloads -----

    fn downloads(&mut self, ui: &mut Ui, actions: &mut Actions) {
        intro(
            ui,
            "Download lossless music",
            "Paste track or collection links. Flacora's installed extensions handle the rest.",
        );
        self.link_field(ui);
        ui.add_space(4.0);
        self.route(ui);
        let palette = widgets::palette(ui);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Save to").size(13.0).color(palette.weak_text));
            let folder = self.app.settings.output.display().to_string();
            let link = egui::Link::new(RichText::new(folder).size(13.0).color(palette.accent_text));
            if ui
                .add(link)
                .on_hover_text("Open the download folder")
                .clicked()
            {
                self.app.open_output();
            }
        });
        ui.add_space(24.0);
        self.queue(ui, actions);
    }

    /// The field the links go in, and its button. Enter starts the downloads; Shift and Enter
    /// make a new line.
    fn link_field(&mut self, ui: &mut Ui) {
        let app = &mut self.app;
        let text = app.url.text.trim();
        let has_links = !text.is_empty();
        // One link to a collection is opened in the catalog, to choose from.
        let browse = text.split_whitespace().count() == 1 && flacora::catalog::is_catalog_url(text);
        let label = if browse { "Browse" } else { "Download" };
        let id = Id::unique("flacora-links");
        // Taken before the field sees it, which would make a new line of it.
        let enter = ui.memory(|memory| memory.has_focus(id))
            && ui.input_mut(|input| {
                !input.modifiers.shift && input.consume_key(Modifiers::NONE, Key::Enter)
            });
        let mut start = enter && has_links;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let width = (ui.available_width() - 152.0).clamp(160.0, FIELD_MAX);
            let edit = egui::TextEdit::multiline(&mut app.url.text)
                .id(id)
                .desired_rows(1)
                .hint_text("Paste track or collection links…");
            if widgets::text_field(ui, edit, Icon::Download, width).changed() {
                app.set_batch_service(None);
            }
            ui.add_enabled_ui(has_links && app.importing == 0, |ui| {
                if widgets::pill_button(ui, Some(Icon::Download), label, label, true).clicked() {
                    start = true;
                }
            });
        });
        if start {
            app.enqueue();
        }
    }

    /// What will take the link being typed: its service, the extension, and the extension's
    /// options.
    fn route(&mut self, ui: &mut Ui) {
        let palette = widgets::palette(ui);
        let app = &mut self.app;
        if !app.loaded {
            note(ui, "Loading extensions…", palette.weak_text);
            return;
        }
        let Some(host) = app.host() else {
            note(
                ui,
                "Compatible with Tidal, Qobuz, Amazon Music, Deezer and link resolvers.",
                palette.weak_text,
            );
            return;
        };
        let mut prefer = None;
        let mut pick = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if let Some(service) = services::detect(&host) {
                badge(ui, service.name);
            }
            let candidates = app.candidates_for(&host);
            let Some(selected) = app.selected_for(&host) else {
                match app.resolver_for(&host) {
                    Some(resolver) => note(
                        ui,
                        &format!(
                            "{} finds this track on an available download service.",
                            resolver.manifest.name
                        ),
                        palette.weak_text,
                    ),
                    None => note(
                        ui,
                        &format!(
                            "No installed extension handles {host}. Install one under Extensions."
                        ),
                        palette.warning,
                    ),
                }
                return;
            };
            if candidates.len() > 1 {
                let names: Vec<&str> = candidates
                    .iter()
                    .map(|candidate| candidate.manifest.name.as_str())
                    .collect();
                let chosen = candidates
                    .iter()
                    .position(|candidate| candidate.manifest.id == selected.manifest.id)
                    .unwrap_or(0);
                if let Some(picked) = widgets::dropdown(ui, "Downloader", &names, chosen)
                    && let Some(candidate) = candidates.get(picked)
                {
                    prefer = Some(candidate.manifest.id.clone());
                }
            }
            let id = &selected.manifest.id;
            for option in &selected.manifest.options {
                let labels: Vec<&str> = option
                    .choices
                    .iter()
                    .map(|choice| choice.label.as_str())
                    .collect();
                let chosen = app.pick_index(id, option);
                if let Some(picked) = widgets::dropdown(ui, &option.label, &labels, chosen) {
                    pick = Some((id.clone(), option.key.clone(), picked));
                }
            }
        });
        if let Some(extension) = prefer {
            app.set_preferred(&App::service_key(&host), Some(extension));
        }
        if let Some((extension, option, index)) = pick {
            app.set_pick(&extension, &option, index);
        }
    }

    fn queue(&mut self, ui: &mut Ui, actions: &mut Actions) {
        let palette = widgets::palette(ui);
        let app = &mut self.app;
        let active = app.active_jobs();
        let state = QueueState {
            active,
            queued: app.jobs.iter().any(|job| job.status == Status::Queued),
            failed: app
                .jobs
                .iter()
                .any(|job| matches!(job.status, Status::Failed(_) | Status::Cancelled)),
            finished: app.jobs.iter().any(Job::is_finished),
        };
        // The buttons are beside the heading when the page is wide enough, under it otherwise.
        let beside = ui.available_width() >= QUEUE_BUTTONS_BESIDE;
        ui.horizontal(|ui| {
            widgets::section_heading(ui, "Queue", None);
            if !app.jobs.is_empty() {
                let count = if active > 0 {
                    format!("{active} active")
                } else {
                    plural(app.jobs.len(), "download", "downloads")
                };
                ui.label(RichText::new(count).size(13.0).color(palette.weak_text));
            }
            if beside {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    queue_buttons(ui, app, &state);
                });
            }
        });
        if !beside && state.has_buttons() {
            // A line of its own, as high as its buttons (a layout alone would take the page).
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    queue_buttons(ui, app, &state);
                });
            });
        }
        if app.jobs.is_empty() {
            empty_state(
                ui,
                if app.installed.is_empty() && app.loaded {
                    "Install a Flacora extension in Extensions, then paste a music link."
                } else {
                    "Nothing in the queue. Paste a link above to begin."
                },
            );
            return;
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for (filter, label) in QUEUE_FILTERS {
                if widgets::chip(ui, label, app.queue_filter == filter).clicked() {
                    app.queue_filter = filter;
                }
            }
        });
        ui.add_space(6.0);
        // Once for the list: a whole album fails for the same reason.
        if app.connection_may_be_why() {
            note(ui, VPN_HINT, palette.warning);
            ui.add_space(4.0);
        }
        let Self { app, covers, .. } = self;
        let filter = app.queue_filter;
        let mut shown = 0;
        rows(ui, |ui| {
            for job in app.jobs.iter().filter(|job| in_filter(filter, job)) {
                shown += 1;
                job_row(ui, app, covers, job, actions);
            }
        });
        if shown == 0 {
            empty_state(ui, "No downloads match this filter.");
        }
    }

    // ----- Catalog -----

    fn catalog(&mut self, ui: &mut Ui, actions: &mut Actions) {
        intro(
            ui,
            "Browse music catalogs",
            "Search installed providers, open collections and send selected tracks to Downloads.",
        );
        let palette = widgets::palette(ui);
        let app = &mut self.app;
        if app.catalog_providers().next().is_none() {
            if app.loaded {
                empty_state(
                    ui,
                    "Install a catalog extension under Extensions to search and browse your services.",
                );
            } else {
                note(ui, "Loading extensions…", palette.weak_text);
            }
            return;
        }
        // Asking the catalog for something else gives up an album that it was listing to
        // download it.
        let mut interrupted = false;
        let mut provider = None;
        let chosen = app
            .chosen_catalog_provider()
            .map(|provider| provider.manifest.id.as_str());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for candidate in app.catalog_providers() {
                let manifest = &candidate.manifest;
                let name = manifest.name.strip_suffix(" Web").unwrap_or(&manifest.name);
                if widgets::chip(ui, name, chosen == Some(manifest.id.as_str())).clicked() {
                    provider = Some(manifest.id.clone());
                }
            }
        });
        if let Some(provider) = provider {
            app.catalog.select_provider(provider);
            interrupted = true;
        }
        ui.add_space(6.0);
        let mut search = false;
        let mut home = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let width = (ui.available_width() - 2.0 * 140.0).clamp(160.0, FIELD_MAX);
            let edit = egui::TextEdit::singleline(&mut app.catalog.input.text)
                .hint_text("Search or paste a music link…");
            let field = widgets::text_field(ui, edit, Icon::Search, width);
            search = field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            search |=
                widgets::pill_button(ui, None, "Search", "Search the catalog", true).clicked();
            home = widgets::pill_button(ui, Some(Icon::Home), "Home Feed", "Home Feed", false)
                .clicked();
        });
        if search {
            app.submit_catalog();
            interrupted = true;
        } else if home {
            app.toggle_catalog_home();
            interrupted = true;
        }
        ui.add_space(14.0);
        if app.catalog.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                let text = match &self.collecting {
                    Some(title) => {
                        format!("Listing the tracks of \u{201c}{title}\u{201d} to download them…")
                    }
                    None => "Loading catalog…".to_owned(),
                };
                ui.label(RichText::new(text).color(palette.weak_text));
                if ui.button("Cancel").clicked() {
                    app.catalog.cancel();
                    interrupted = true;
                }
            });
        }
        if let Some(error) = &app.catalog.error {
            let mut retry = false;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(error).color(palette.warning));
                retry = app.catalog.can_retry() && ui.button("Try Again").clicked();
            });
            if retry {
                app.retry_catalog();
            }
        }
        if interrupted {
            self.collecting = None;
        }
        let Self {
            app,
            covers,
            catalog_kind,
            ..
        } = self;
        let Some(result) = &app.catalog.result else {
            if !app.catalog.busy() && app.catalog.error.is_none() {
                empty_state(
                    ui,
                    "Choose a provider, search, paste a link, or open Home Feed.",
                );
            }
            return;
        };
        let of_kind = |kind: CatalogKind| result.items.iter().filter(move |item| item.kind == kind);
        let kinds: Vec<CatalogKind> = CATALOG_KINDS
            .into_iter()
            .filter(|kind| of_kind(*kind).next().is_some())
            .collect();
        // A kind this result has nothing of is no filter.
        let kind = catalog_kind.filter(|kind| kinds.contains(kind));
        let selected = app.catalog.selected.len();
        let tracks = of_kind(CatalogKind::Track).count();
        // The buttons first, from the right: the title takes the room they leave.
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if selected > 0 {
                    let send = format!("To Downloads ({selected})");
                    if widgets::accent_button(ui, &send).clicked() {
                        actions.app(App::prepare_catalog_tracks);
                    }
                    if ui.button("Clear Selection").clicked() {
                        actions.app(|app| app.catalog.selected.clear());
                    }
                }
                let lists_tracks = kind.is_none_or(|kind| kind == CatalogKind::Track);
                if selected < tracks && lists_tracks && ui.button("Select All Tracks").clicked() {
                    actions.app(|app| {
                        let Some(result) = &app.catalog.result else {
                            return;
                        };
                        let tracks = result.items.iter();
                        let tracks = tracks.filter(|item| item.kind == CatalogKind::Track);
                        let addresses: Vec<String> = tracks.map(|item| item.url.clone()).collect();
                        app.catalog.selected.extend(addresses);
                    });
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if app.catalog.can_go_back()
                        && widgets::icon_button(
                            ui,
                            Icon::Back,
                            "Back in the catalog",
                            30.0,
                            IconLook::Strong,
                        )
                        .clicked()
                    {
                        actions.push(|state| {
                            state.collecting = None;
                            state.app.catalog.back();
                        });
                    }
                    let title = RichText::new(&result.title).font(font(Weight::Semibold, 17.0));
                    ui.add(Label::new(title).truncate());
                });
            });
        });
        // What the result lists, to show one kind of it: the albums among the tracks.
        if kinds.len() > 1 {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if widgets::chip(ui, "All", kind.is_none()).clicked() {
                    *catalog_kind = None;
                }
                for candidate in &kinds {
                    if widgets::chip(ui, candidate.plural(), kind == Some(*candidate)).clicked() {
                        *catalog_kind = Some(*candidate);
                    }
                }
            });
        }
        if !result.note.is_empty() {
            note(ui, &result.note, palette.weak_text);
        }
        ui.add_space(4.0);
        rows(ui, |ui| {
            catalog_rows(ui, app, covers, result, kind, actions);
        });
        if result.next.is_some() && !app.catalog.busy() {
            ui.add_space(12.0);
            if ui.button("Load More").clicked() {
                actions.app(App::catalog_more);
            }
        }
    }

    // ----- Library -----

    fn library(&mut self, ui: &mut Ui, actions: &mut Actions) {
        intro(
            ui,
            "Your downloads",
            "Play music in RustMusic, inspect files, add metadata or download a track again.",
        );
        let palette = widgets::palette(ui);
        let has_history = !self.app.history.is_empty();
        let mut export = false;
        ui.horizontal(|ui| {
            let app = &mut self.app;
            let width = (ui.available_width() - 360.0).clamp(160.0, FIELD_MAX);
            let edit =
                egui::TextEdit::singleline(&mut app.search.text).hint_text("Search your downloads");
            widgets::text_field(ui, edit, Icon::Search, width);
            ui.add_space(4.0);
            let chosen = LibrarySort::ALL
                .iter()
                .position(|sort| *sort == app.library_sort)
                .unwrap_or(0);
            if let Some(picked) = widgets::dropdown(ui, "Sort the downloads", &SORTS, chosen)
                && let Some(sort) = LibrarySort::ALL.get(picked)
            {
                app.library_sort = *sort;
            }
            ui.add_enabled_ui(has_history, |ui| {
                export = ui.button("Export…").clicked();
                if ui.button("Clear…").clicked() {
                    self.library_confirm_clear = true;
                }
            });
        });
        if export {
            self.export_library();
        }
        if self.library_confirm_clear && has_history {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Clear the download history? Music files are kept.");
                if widgets::accent_button(ui, "Clear History").clicked() {
                    self.app.clear_history();
                    self.library_confirm_clear = false;
                }
                if ui.button("Cancel").clicked() {
                    self.library_confirm_clear = false;
                }
            });
        }
        let Self { app, covers, .. } = self;
        // The services the downloads came from, in a steady order.
        let services: BTreeSet<&str> = app
            .history
            .iter()
            .map(|entry| entry.service.as_str())
            .filter(|service| !service.is_empty())
            .collect();
        if services.len() > 1 {
            ui.add_space(6.0);
            let active = app.active_library_service();
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if widgets::chip(ui, "All", active.is_none()).clicked() {
                    actions.app(|app| app.library_service = None);
                }
                for service in &services {
                    let chosen = active.is_some_and(|active| active.eq_ignore_ascii_case(service));
                    if widgets::chip(ui, service, chosen).clicked() {
                        let service = (*service).to_owned();
                        actions.app(move |app| app.library_service = Some(service));
                    }
                }
            });
        }
        ui.add_space(10.0);
        let shown = app.filtered_history();
        if shown.is_empty() {
            empty_state(
                ui,
                if has_history {
                    "No downloads match this view."
                } else {
                    "Nothing downloaded yet. What Flacora downloads is listed here."
                },
            );
            return;
        }
        ui.label(
            RichText::new(plural(shown.len(), "download", "downloads"))
                .size(13.0)
                .color(palette.weak_text),
        );
        ui.add_space(2.0);
        let view = HistoryView {
            lookups: app
                .installed
                .iter()
                .filter(|extension| extension.manifest.supports_lookup())
                .collect(),
            now: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
        };
        rows(ui, |ui| {
            for (index, entry) in shown {
                library_row(ui, app, covers, &view, index, entry, actions);
            }
        });
    }

    // ----- Extensions -----

    fn extensions(&mut self, ui: &mut Ui, actions: &mut Actions) {
        intro(
            ui,
            "Flacora extensions",
            "Downloaders, resolvers, catalog metadata and lyrics are installed locally as .fext packages.",
        );
        let palette = widgets::palette(ui);
        let mut install = false;
        ui.horizontal(|ui| {
            let app = &mut self.app;
            install = widgets::pill_button(
                ui,
                Some(Icon::Download),
                "Install Extension…",
                "Install Extension…",
                true,
            )
            .clicked();
            ui.add_space(4.0);
            if !app.installed.is_empty() {
                ui.add_enabled_ui(!app.any_checking(), |ui| {
                    if ui.button("Check Status").clicked() {
                        app.check_all();
                    }
                });
                let checking = app.extension_update_check == CheckState::Checking;
                ui.add_enabled_ui(!checking, |ui| {
                    if ui.button("Check Updates").clicked() {
                        app.check_extension_updates();
                    }
                });
            }
        });
        if install {
            self.choose_packages();
        }
        let app = &self.app;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(
                RichText::new("You can also drop .fext packages anywhere in this window.")
                    .size(13.0)
                    .color(palette.weak_text),
            );
            ui.add(egui::Hyperlink::from_label_and_url(
                RichText::new("Get Extensions on Rentry")
                    .size(13.0)
                    .color(palette.accent_text),
                "https://rentry.org/flacora",
            ));
        });
        if let Some((text, colour)) = update_summary(app, &palette) {
            note(ui, &text, colour);
        }
        if app.importing > 0 {
            ui.horizontal(|ui| {
                ui.spinner();
                let text = format!(
                    "Installing {}…",
                    plural(app.importing, "package", "packages")
                );
                ui.label(RichText::new(text).color(palette.weak_text));
            });
        }
        if app.installed.is_empty() {
            if app.loaded {
                empty_state(
                    ui,
                    "No extensions installed. Choose Install Extension or drop a .fext package.",
                );
            }
            return;
        }
        ui.add_space(12.0);
        rows(ui, |ui| {
            for extension in &app.installed {
                extension_row(ui, app, extension, actions);
            }
        });
    }

    // ----- Settings -----

    fn settings(&mut self, ui: &mut Ui, music_folder: Option<&Path>) {
        let palette = widgets::palette(ui);
        intro(
            ui,
            "Download settings",
            "Flacora follows RustMusic's theme and keeps its extensions, settings and history in RustMusic's own folder.",
        );
        let mut change_folder = false;
        let app = &mut self.app;
        settings_group(ui, &palette, "Downloads", |ui| {
            path_label(ui, &app.settings.output, palette.text);
            group_hairline(ui, &palette);
            ui.horizontal(|ui| {
                change_folder = ui.button("Change…").clicked();
                if ui.button("Reset").clicked() {
                    app.set_use_music_folder(false, None);
                    app.set_output(store::default_output());
                }
                if ui.button("Open Folder").clicked() {
                    app.open_output();
                }
            });
            group_hairline(ui, &palette);
            ui.add_enabled_ui(music_folder.is_some(), |ui| {
                let mut linked = app.settings.use_music_folder;
                if widgets::switch(ui, &mut linked, "Use RustMusic's Music Folder").changed() {
                    app.set_use_music_folder(linked, music_folder.map(Path::to_path_buf));
                }
            });
            note(
                ui,
                "New files appear in RustMusic automatically through its folder watcher.",
                palette.weak_text,
            );
            group_hairline(ui, &palette);
            setting_row(ui, "File Name", |ui| {
                let labels = Filename::ALL.map(Filename::label);
                let chosen = Filename::ALL
                    .iter()
                    .position(|filename| *filename == app.settings.layout.filename)
                    .unwrap_or(0);
                if let Some(picked) = widgets::dropdown(ui, "File Name", &labels, chosen)
                    && let Some(filename) = Filename::ALL.get(picked)
                {
                    app.set_output_layout(OutputLayout {
                        filename: *filename,
                        ..app.settings.layout
                    });
                }
            });
            group_hairline(ui, &palette);
            setting_row(ui, "Folder Organization", |ui| {
                let labels = Folders::ALL.map(Folders::label);
                let chosen = Folders::ALL
                    .iter()
                    .position(|folders| *folders == app.settings.layout.folders)
                    .unwrap_or(0);
                if let Some(picked) = widgets::dropdown(ui, "Folder Organization", &labels, chosen)
                    && let Some(folders) = Folders::ALL.get(picked)
                {
                    app.set_output_layout(OutputLayout {
                        folders: *folders,
                        ..app.settings.layout
                    });
                }
            });
            if app.download_tag_writers().next().is_some() {
                group_hairline(ui, &palette);
                let mut auto_tag = app.settings.auto_tag;
                if widgets::switch(ui, &mut auto_tag, "Automatically Tag Downloads").changed() {
                    app.toggle_auto_tag();
                }
            }
        });
        settings_group(ui, &palette, "Default extensions", |ui| {
            let mut prefer = None;
            let mut any = false;
            for service in services::SERVICES
                .iter()
                .take(services::PRIMARY_DOWNLOAD_COUNT)
            {
                let candidates = app.installed_downloaders_for(service.primary_host());
                if candidates.len() < 2 {
                    continue;
                }
                if any {
                    group_hairline(ui, &palette);
                }
                any = true;
                let mut labels = vec!["Automatic"];
                labels.extend(
                    candidates
                        .iter()
                        .map(|candidate| candidate.manifest.name.as_str()),
                );
                // "Automatic" comes first, before the extensions.
                let chosen = app
                    .settings
                    .preferred
                    .get(service.key)
                    .and_then(|id| {
                        candidates
                            .iter()
                            .position(|candidate| &candidate.manifest.id == id)
                    })
                    .map_or(0, |at| at + 1);
                setting_row(ui, service.name, |ui| {
                    if let Some(picked) = widgets::dropdown(ui, service.name, &labels, chosen) {
                        let extension = picked
                            .checked_sub(1)
                            .and_then(|at| candidates.get(at))
                            .map(|candidate| candidate.manifest.id.clone());
                        prefer = Some((service.key, extension));
                    }
                });
            }
            if let Some((service, extension)) = prefer {
                app.set_preferred(service, extension);
            }
            if !any {
                note(
                    ui,
                    "One extension per service. A choice appears here when two extensions \
                     support the same service.",
                    palette.weak_text,
                );
            }
        });
        settings_group(ui, &palette, "Queue and helpers", |ui| {
            setting_row(ui, "Concurrent Downloads", |ui| {
                let count = app.settings.max_concurrent_jobs.clamp(1, 4);
                let options = [(1, "1"), (2, "2"), (3, "3"), (4, "4")];
                if let Some(picked) = widgets::segmented_sized(ui, &options, count, 44.0) {
                    app.set_max_concurrent_jobs(picked);
                }
            });
            group_hairline(ui, &palette);
            let tools = app.tools.as_ref();
            let ffmpeg = tools.and_then(|tools| tools.ffmpeg.as_deref());
            let browser = tools.and_then(|tools| tools.browser.as_deref());
            setting_row(ui, "FFmpeg", |ui| {
                let text = ffmpeg.unwrap_or("Available on demand when required");
                ui.label(RichText::new(text).size(13.0).color(palette.weak_text));
            });
            setting_row(ui, "CloakBrowser", |ui| {
                let text = browser.unwrap_or("Downloads on first use when required");
                ui.label(RichText::new(text).size(13.0).color(palette.weak_text));
            });
            group_hairline(ui, &palette);
            if ui.button("Refresh Helpers").clicked() {
                app.refresh_tools();
            }
        });
        settings_group(ui, &palette, "Storage", |ui| {
            path_label(ui, &app.paths.root, palette.text);
            note(
                ui,
                "Flacora's extensions, settings and download history.",
                palette.weak_text,
            );
            group_hairline(ui, &palette);
            ui.horizontal(|ui| {
                if ui.button("Open Folder").clicked() {
                    app.open(&app.paths.root.to_string_lossy());
                }
                if ui.button("Clean Cover Cache").clicked() {
                    app.clear_cover_cache();
                }
            });
            note(
                ui,
                "Cleaning removes unused artwork; downloaded files are never deleted.",
                palette.weak_text,
            );
            group_hairline(ui, &palette);
            note(
                ui,
                "Flacora is an independent open-source project. Download only content you \
                 have permission to use.",
                palette.weak_text,
            );
            ui.add(egui::Hyperlink::from_label_and_url(
                RichText::new("Flacora on GitHub").color(palette.accent_text),
                "https://github.com/spotbye/Flacora",
            ));
        });
        if change_folder {
            self.choose_folder();
        }
    }

    // ----- Notices -----

    /// Flacora's notices (what was done, with Undo; what went wrong) just above the floating
    /// player, and above what is already shown there, `above` points high. Returns the height
    /// they take.
    pub(crate) fn notices(&mut self, ctx: &egui::Context, palette: &Palette, above: f32) -> f32 {
        if self.app.info.is_none() && self.app.notice.is_none() {
            return 0.0;
        }
        #[derive(Clone, Copy)]
        enum Asked {
            Undo,
            Dismiss { warning: bool },
        }
        let mut asked = None;
        let mut hovered = [false; 2];
        let app = &self.app;
        let shown = egui::Area::new(Id::unique("flacora-notices"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -PILL_SPACE - 14.0 - above))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for (warning, notice) in [(false, &app.info), (true, &app.notice)] {
                    let Some(notice) = notice else { continue };
                    let colour = match notice.kind {
                        NotificationKind::Success => palette.text,
                        NotificationKind::Warning | NotificationKind::Error => palette.warning,
                    };
                    let frame = notice_frame(ui, |ui| {
                        ui.horizontal(|ui| {
                            let galley = ui.painter().layout(
                                notice.message.clone(),
                                font(Weight::Regular, 13.5),
                                colour,
                                420.0,
                            );
                            let (rect, text) =
                                ui.allocate_exact_size(galley.size(), Sense::hover());
                            text.widget_info(|| {
                                WidgetInfo::labeled(Role::Label, true, &notice.message)
                            });
                            ui.painter().galley(rect.min, galley, colour);
                            // As the notice of an update: its action is the accent button.
                            if !warning
                                && app.undo.is_some()
                                && widgets::accent_button(ui, "Undo").clicked()
                            {
                                asked = Some(Asked::Undo);
                            }
                            let label = if warning {
                                "Dismiss the warning"
                            } else {
                                "Dismiss the notice"
                            };
                            if widgets::icon_button(ui, Icon::Close, label, 24.0, IconLook::Plain)
                                .clicked()
                            {
                                asked = Some(Asked::Dismiss { warning });
                            }
                        });
                    });
                    if let Some(slot) = hovered.get_mut(usize::from(warning)) {
                        *slot = frame.response.contains_pointer();
                    }
                    ui.add_space(8.0);
                }
            });
        // A notice stays while the pointer is on it.
        self.app.info_hovered = hovered[0];
        self.app.notice_hovered = hovered[1];
        match asked {
            Some(Asked::Undo) => self.app.undo_last(),
            Some(Asked::Dismiss { warning: true }) => self.app.notice = None,
            Some(Asked::Dismiss { warning: false }) => self.app.dismiss_info(),
            None => {}
        }
        shown.response.rect.height()
    }
}
