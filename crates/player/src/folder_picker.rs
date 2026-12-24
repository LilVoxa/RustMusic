//! A folder chooser drawn inside the window: pure Rust, the same on every system, and no GTK
//! needed on Linux. Folders are listed on a background thread.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use eframe::egui::{self, Key, Ui, vec2};
use rustmusic_core::text::comparable;

use crate::theme::{CARD_RADIUS, PANEL_RADIUS, Weight, font};
use crate::widgets::{self, Icon, IconLook};

/// Most sub-folders listed.
const MAX_ENTRIES: usize = 5000;

/// What the listener did with the chooser this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerOutcome {
    /// Still choosing.
    Open,
    Chosen(PathBuf),
    Cancelled,
}

enum Listing {
    Loading(Receiver<Result<Vec<(String, PathBuf)>, String>>),
    Ready(Vec<(String, PathBuf)>),
    Failed(String),
}

/// The folder chooser.
pub struct FolderPicker {
    current: PathBuf,
    path_text: String,
    listing: Listing,
    places: Vec<(String, PathBuf)>,
    ctx: egui::Context,
}

impl FolderPicker {
    /// Opens the chooser at `start`, or else in the music or home folder.
    pub fn new(ctx: &egui::Context, start: Option<&Path>) -> Self {
        let user = directories::UserDirs::new();
        let home = user.as_ref().map(|dirs| dirs.home_dir().to_path_buf());
        let music = user
            .as_ref()
            .and_then(|dirs| dirs.audio_dir())
            .map(Path::to_path_buf);
        let mut places = Vec::new();
        if let Some(home) = &home {
            places.push(("Home".to_owned(), home.clone()));
        }
        if let Some(music) = &music {
            places.push(("Music".to_owned(), music.clone()));
        }
        if cfg!(windows) {
            places.extend(drives());
        } else {
            places.push(("Computer".to_owned(), PathBuf::from("/")));
        }
        let start = start
            .filter(|path| path.is_dir())
            .map(Path::to_path_buf)
            .or(music.filter(|path| path.is_dir()))
            .or(home)
            .unwrap_or_else(|| PathBuf::from("/"));
        let mut picker = Self {
            current: PathBuf::new(),
            path_text: String::new(),
            listing: Listing::Ready(Vec::new()),
            places,
            ctx: ctx.clone(),
        };
        picker.open(start);
        picker
    }

    /// The folder shown.
    pub fn current(&self) -> &Path {
        &self.current
    }

    fn open(&mut self, folder: PathBuf) {
        if folder.as_os_str().is_empty() {
            // "This computer": the drives (Windows only).
            self.path_text.clear();
            self.current = folder;
            self.listing = Listing::Ready(drives());
            return;
        }
        let folder = dunce::canonicalize(&folder).unwrap_or(folder);
        self.path_text = folder.to_string_lossy().into_owned();
        self.current = folder.clone();
        let (sender, receiver) = mpsc::channel();
        let ctx = self.ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("rustmusic-folders".to_owned())
            .spawn(move || {
                let _ = sender.send(list_folders(&folder));
                ctx.request_repaint();
            });
        self.listing = match spawned {
            Ok(_) => Listing::Loading(receiver),
            Err(error) => Listing::Failed(format!("The folder could not be listed: {error}")),
        };
    }

    fn poll(&mut self) {
        if let Listing::Loading(receiver) = &self.listing
            && let Ok(result) = receiver.try_recv()
        {
            self.listing = match result {
                Ok(entries) => Listing::Ready(entries),
                Err(message) => Listing::Failed(message),
            };
        }
    }

    /// Draws the chooser as a modal window.
    pub fn show(&mut self, ctx: &egui::Context) -> PickerOutcome {
        self.poll();
        let mut outcome = PickerOutcome::Open;
        let mut go_to: Option<PathBuf> = None;
        let modal = egui::Modal::new(egui::Id::unique("folder-picker"))
            .frame(egui::Frame::NONE)
            .backdrop_color(egui::Color32::from_black_alpha(70))
            .show(ctx, |ui| {
                widgets::glass_frame(ui, PANEL_RADIUS, egui::Margin::same(22), |ui| {
                    ui.set_width(580.0);
                    let palette = widgets::palette(ui);
                    ui.label(
                        egui::RichText::new("Choose your music folder")
                            .font(font(Weight::Bold, 20.0))
                            .extra_letter_spacing(-0.2),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Pick the folder that holds your music; sub-folders are included.",
                        )
                        .color(palette.weak_text),
                    );
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        let up = up_target(&self.current);
                        ui.add_enabled_ui(up.is_some(), |ui| {
                            if widgets::icon_button(
                                ui,
                                Icon::Up,
                                "Parent folder",
                                30.0,
                                IconLook::Plain,
                            )
                            .clicked()
                            {
                                go_to = up.clone();
                            }
                        });
                        let field = ui.add(
                            egui::TextEdit::singleline(&mut self.path_text)
                                .desired_width(ui.available_width())
                                .hint_text("Folder path"),
                        );
                        if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            go_to = Some(PathBuf::from(self.path_text.trim()));
                        }
                    });

                    ui.horizontal(|ui| {
                        for (name, path) in &self.places {
                            if ui.button(name.as_str()).clicked() {
                                go_to = Some(path.clone());
                            }
                        }
                    });
                    ui.add_space(4.0);

                    let list_frame = egui::Frame::new()
                        .fill(palette.control)
                        .corner_radius(egui::CornerRadius::same(CARD_RADIUS))
                        .inner_margin(egui::Margin::same(6));
                    list_frame.show(ui, |ui| {
                        ui.set_min_height(280.0);
                        egui::ScrollArea::vertical()
                            .id_salt("folder-list")
                            .max_height(280.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| match &self.listing {
                                Listing::Loading(_) => {
                                    ui.label(
                                        egui::RichText::new("Reading the folder…")
                                            .color(palette.weak_text),
                                    );
                                }
                                Listing::Failed(message) => {
                                    ui.label(egui::RichText::new(message).color(palette.warning));
                                }
                                Listing::Ready(entries) if entries.is_empty() => {
                                    ui.label(
                                        egui::RichText::new("No sub-folders here.")
                                            .color(palette.weak_text),
                                    );
                                }
                                Listing::Ready(entries) => {
                                    for (name, path) in entries {
                                        if folder_row(ui, name).clicked() {
                                            go_to = Some(path.clone());
                                        }
                                    }
                                }
                            });
                    });

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let shown = if self.current.as_os_str().is_empty() {
                            "This computer".to_owned()
                        } else {
                            self.current.to_string_lossy().into_owned()
                        };
                        // Only a folder that could be listed can be chosen.
                        let can_choose = matches!(self.listing, Listing::Ready(_))
                            && !self.current.as_os_str().is_empty();
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let chosen = ui
                                .add_enabled_ui(can_choose, |ui| {
                                    widgets::accent_button(ui, "Use this folder").clicked()
                                })
                                .inner;
                            if chosen {
                                outcome = PickerOutcome::Chosen(self.current.clone());
                            }
                            if ui.button("Cancel").clicked() {
                                outcome = PickerOutcome::Cancelled;
                            }
                            // The path takes the room the buttons leave.
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    let text = egui::RichText::new(&shown)
                                        .color(palette.weak_text)
                                        .small();
                                    ui.add(egui::Label::new(text).truncate())
                                        .on_hover_text(shown);
                                },
                            );
                        });
                    });
                });
            });
        if modal.should_close() && outcome == PickerOutcome::Open {
            outcome = PickerOutcome::Cancelled;
        }
        if let Some(folder) = go_to {
            self.open(folder);
        }
        outcome
    }
}

fn folder_row(ui: &mut Ui, name: &str) -> egui::Response {
    let palette = widgets::palette(ui);
    let (rect, response) = widgets::row(ui, 32.0, name, false);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let icon = egui::Rect::from_min_size(rect.left_top() + vec2(10.0, 7.0), vec2(18.0, 18.0));
        widgets::paint_icon(
            painter,
            icon,
            Icon::Folder,
            palette.accent.gamma_multiply(0.85),
        );
        widgets::paint_line(
            painter,
            rect.left_top() + vec2(38.0, 8.0),
            name,
            egui::FontId::proportional(14.5),
            palette.text,
            rect.width() - 48.0,
        );
    }
    response
}

/// Where "parent folder" leads: the parent, or on Windows "This computer" (the drives) from
/// the root of a drive or a network share.
fn up_target(current: &Path) -> Option<PathBuf> {
    match current.parent() {
        Some(parent) => Some(parent.to_path_buf()),
        None if cfg!(windows) && !current.as_os_str().is_empty() => Some(PathBuf::new()),
        None => None,
    }
}

/// The drives of the computer, as `("D:", "D:\\")`. Windows only; empty elsewhere.
#[cfg(windows)]
pub fn drives() -> Vec<(String, PathBuf)> {
    // SAFETY: `GetLogicalDrives` takes no argument and only returns a bit mask of the drive
    // letters in use; it touches no memory of ours and does not access the drives, so an empty
    // card reader cannot make it wait or show a dialog.
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    drives_from_mask(mask)
}

/// The drives of the computer (Windows only).
#[cfg(not(windows))]
pub fn drives() -> Vec<(String, PathBuf)> {
    Vec::new()
}

/// Drive names and roots from a `GetLogicalDrives` bit mask (bit 0 is A:).
pub fn drives_from_mask(mask: u32) -> Vec<(String, PathBuf)> {
    ('A'..='Z')
        .zip(0..26u32)
        .filter(|(_, bit)| mask & (1 << bit) != 0)
        .map(|(letter, _)| (format!("{letter}:"), PathBuf::from(format!("{letter}:\\"))))
        .collect()
}

/// Whether a folder is hidden: a name starting with a dot, or on Windows the hidden or system
/// attribute.
fn is_hidden(entry: &std::fs::DirEntry) -> bool {
    entry.file_name().to_string_lossy().starts_with('.') || has_hidden_attribute(entry)
}

#[cfg(windows)]
fn has_hidden_attribute(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};
    entry.metadata().is_ok_and(|metadata| {
        metadata.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
    })
}

#[cfg(not(windows))]
fn has_hidden_attribute(_entry: &std::fs::DirEntry) -> bool {
    false
}

/// The visible sub-folders of `folder`, sorted by name without case.
pub fn list_folders(folder: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let entries = std::fs::read_dir(folder)
        .map_err(|error| format!("This folder cannot be opened: {error}"))?;
    let mut folders: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir() && !is_hidden(entry))
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .take(MAX_ENTRIES)
        .collect();
    folders.sort_by_cached_key(|(name, _)| comparable(name));
    Ok(folders)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_folders_are_listed_by_name_without_hidden_ones() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["beta", "Alpha", ".hidden", "gamma"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("file.txt"), b"x").unwrap();
        let names: Vec<String> = list_folders(dir.path())
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["Alpha", "beta", "gamma"]);
        assert!(list_folders(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn drives_come_from_the_bit_mask() {
        let drives = drives_from_mask(0b1101);
        let names: Vec<&str> = drives.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["A:", "C:", "D:"]);
        assert_eq!(drives[2].1, PathBuf::from("D:\\"));
        assert!(drives_from_mask(0).is_empty());
        assert_eq!(drives_from_mask(u32::MAX).len(), 26);
    }

    #[test]
    fn the_root_has_a_parent_only_on_windows() {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        assert_eq!(up_target(Path::new(root)).is_some(), cfg!(windows));
        assert_eq!(up_target(Path::new("")), None);
    }
}
