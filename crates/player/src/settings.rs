//! The player's settings, kept in a small JSON file in the operating system's configuration
//! folder for the app, and where that folder and the cache folder are.
//!
//! A missing file gives the defaults. A damaged file also gives the defaults (with a message);
//! it is replaced the next time a setting changes. Unknown fields are ignored and missing ones
//! take their default, so older and newer versions can share the file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::queue::RepeatMode;

/// Name of the settings file.
pub const SETTINGS_FILE: &str = "settings.json";
/// Name of the library cache file.
pub const CACHE_FILE: &str = "library-cache.json";
/// Name of the file that keeps the queue, next to the settings.
pub const QUEUE_FILE: &str = "queue.json";
/// Name of the file that keeps the window's size and position (written by eframe), next to
/// the settings.
pub const WINDOW_FILE: &str = "window.ron";
/// Name of the folder of Flacora's extensions, settings and download history.
pub const FLACORA_FOLDER: &str = "flacora";

/// Light or dark look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// Everything the player remembers between runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The music folder, once chosen.
    pub music_folder: Option<PathBuf>,
    /// Whether missing covers may be looked up on MusicBrainz and the Cover Art Archive.
    pub online: bool,
    pub theme: Theme,
    /// Volume from 0 to 1.
    pub volume: f32,
    pub muted: bool,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    /// Whether the music folder is watched and scanned again by itself after changes.
    pub auto_scan: bool,
    /// Whether a new version is looked for (and installed) a few seconds after each start
    /// and every few hours.
    pub auto_update: bool,
    /// Whether the Discord program on this computer is told what is playing (Rich Presence).
    pub discord_presence: bool,
    /// Solid panes instead of glass.
    pub reduce_transparency: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            music_folder: None,
            online: true,
            theme: Theme::Dark,
            volume: 0.8,
            muted: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            auto_scan: true,
            auto_update: true,
            discord_presence: true,
            reduce_transparency: false,
        }
    }
}

impl Settings {
    /// Reads the settings file. Returns the defaults when it is missing; when it cannot be
    /// read or understood, returns the defaults and a message saying so.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return (Self::default(), None);
            }
            Err(error) => {
                log::warn!("cannot read {}: {error}", path.display());
                return (
                    Self::default(),
                    Some("The settings file could not be read, so the defaults are used.".into()),
                );
            }
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(settings) => (settings.sanitized(), None),
            Err(error) => {
                log::warn!("damaged settings file {}: {error}", path.display());
                (
                    Self::default(),
                    Some("The settings file was damaged, so the defaults are used.".into()),
                )
            }
        }
    }

    /// Writes the settings file, creating its folder. The file is written next to its final
    /// place and then renamed, so a crash cannot leave half a file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        write_atomically(path, text.as_bytes())
    }

    /// Values that make sense: a volume between 0 and 1.
    fn sanitized(mut self) -> Self {
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            Self::default().volume
        };
        self
    }
}

/// Writes `bytes` to `path` through a temporary file in the same folder.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = path
        .parent()
        .ok_or_else(|| io::Error::other("the file has no folder"))?;
    fs::create_dir_all(folder)?;
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// Where the player keeps its files. A `None` path means "do not keep it".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppPaths {
    pub settings_file: Option<PathBuf>,
    pub cache_file: Option<PathBuf>,
    /// The queue and the position in the current track.
    pub queue_file: Option<PathBuf>,
    /// The window's size, position and maximised state.
    pub window_file: Option<PathBuf>,
    /// Flacora's extensions, settings and download history.
    pub flacora_folder: Option<PathBuf>,
    /// The standalone Flacora's data folder, copied into `flacora_folder` when that folder does
    /// not exist yet (the first start of a RustMusic that keeps Flacora's data itself).
    pub flacora_import: Option<PathBuf>,
}

impl AppPaths {
    /// The operating system's folders for the app:
    ///
    /// * Linux: `~/.config/rustmusic/settings.json` and `~/.cache/rustmusic/library-cache.json`
    ///   (or under `$XDG_CONFIG_HOME` and `$XDG_CACHE_HOME`);
    /// * macOS: `~/Library/Application Support/RustMusic/settings.json` and
    ///   `~/Library/Caches/RustMusic/library-cache.json`;
    /// * Windows: `%APPDATA%\RustMusic\config\settings.json` and
    ///   `%LOCALAPPDATA%\RustMusic\cache\library-cache.json`.
    ///
    /// Flacora's data is in `flacora` in the per-user data folder: `~/.local/share/rustmusic`
    /// on Linux, `~/Library/Application Support/RustMusic` on macOS and
    /// `%LOCALAPPDATA%\RustMusic\data` on Windows.
    pub fn system() -> Self {
        match directories::ProjectDirs::from("", "", "RustMusic") {
            Some(dirs) => Self {
                settings_file: Some(dirs.config_dir().join(SETTINGS_FILE)),
                cache_file: Some(dirs.cache_dir().join(CACHE_FILE)),
                queue_file: Some(dirs.config_dir().join(QUEUE_FILE)),
                window_file: Some(dirs.config_dir().join(WINDOW_FILE)),
                flacora_folder: Some(dirs.data_local_dir().join(FLACORA_FOLDER)),
                flacora_import: Some(flacora::store::Paths::detect().root),
            },
            None => {
                log::warn!("no home folder: settings and the library cache are not kept");
                Self::default()
            }
        }
    }

    /// All the files in one folder (for tests and the self-test).
    pub fn in_folder(folder: &Path) -> Self {
        Self {
            settings_file: Some(folder.join(SETTINGS_FILE)),
            cache_file: Some(folder.join(CACHE_FILE)),
            queue_file: Some(folder.join(QUEUE_FILE)),
            window_file: Some(folder.join(WINDOW_FILE)),
            flacora_folder: Some(folder.join(FLACORA_FOLDER)),
            // Never the standalone Flacora's data: the tests stay on their own files.
            flacora_import: None,
        }
    }

    /// The folder of the cache file (where the covers found online are kept).
    pub fn cache_folder(&self) -> Option<&Path> {
        self.cache_file.as_deref().and_then(Path::parent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, warning) = Settings::load(&dir.path().join("settings.json"));
        assert_eq!(settings, Settings::default());
        assert_eq!(warning, None);
        assert!(settings.online, "online extras are on by default");
        assert_eq!(settings.theme, Theme::Dark);
        assert_eq!(settings.music_folder, None);
        assert_eq!(settings.repeat, RepeatMode::Off);
        assert!(settings.auto_scan, "the automatic scan is on by default");
    }

    #[test]
    fn settings_are_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/folder/settings.json");
        let settings = Settings {
            music_folder: Some(dir.path().join("Musique été")),
            online: false,
            theme: Theme::Light,
            volume: 0.25,
            muted: true,
            shuffle: true,
            repeat: RepeatMode::One,
            auto_scan: false,
            auto_update: false,
            discord_presence: false,
            reduce_transparency: true,
        };
        settings.save(&path).unwrap();
        let (read, warning) = Settings::load(&path);
        assert_eq!(read, settings);
        assert_eq!(warning, None);
        assert!(!path.with_extension("json.tmp").exists());

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"theme\": \"light\""), "{text}");
        assert!(text.contains("\"repeat\": \"one\""), "{text}");
        assert!(text.contains("\"auto_scan\": false"), "{text}");
        assert!(text.contains("\"auto_update\": false"), "{text}");
        assert!(text.contains("\"discord_presence\": false"), "{text}");
    }

    #[test]
    fn a_damaged_file_gives_the_defaults_and_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for damaged in ["{ not json", "[1, 2]", "{\"volume\": \"loud\"}", ""] {
            std::fs::write(&path, damaged).unwrap();
            let (settings, warning) = Settings::load(&path);
            assert_eq!(settings, Settings::default(), "{damaged}");
            assert!(warning.unwrap().contains("damaged"), "{damaged}");
        }
    }

    #[test]
    fn missing_and_unknown_fields_are_tolerated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"online": false, "future": 1, "volume": 7}"#).unwrap();
        let (settings, warning) = Settings::load(&path);
        assert_eq!(warning, None);
        assert!(!settings.online);
        assert!((settings.volume - 1.0).abs() < f32::EPSILON, "clamped");
        assert_eq!(settings.theme, Theme::Dark);
    }

    #[test]
    fn a_settings_file_of_an_older_version_turns_the_automatic_scan_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // An older settings file, without `auto_scan`.
        std::fs::write(
            &path,
            r#"{"music_folder": "/music", "online": false, "theme": "light", "volume": 0.5,
                "muted": false, "shuffle": true, "repeat": "all"}"#,
        )
        .unwrap();
        let (settings, warning) = Settings::load(&path);
        assert_eq!(warning, None);
        assert!(settings.auto_scan);
        assert!(settings.shuffle);
        assert_eq!(settings.theme, Theme::Light);
    }

    #[test]
    fn a_settings_file_of_an_older_version_turns_automatic_updates_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // An older settings file, without `auto_update`.
        std::fs::write(
            &path,
            r#"{"music_folder": "/music", "online": true, "theme": "dark", "volume": 0.5,
                "muted": false, "shuffle": false, "repeat": "off", "auto_scan": false}"#,
        )
        .unwrap();
        let (settings, warning) = Settings::load(&path);
        assert_eq!(warning, None);
        assert!(settings.auto_update);
        assert!(!settings.auto_scan);
        assert!(Settings::default().auto_update, "on by default");
    }

    #[test]
    fn a_settings_file_of_an_older_version_turns_discord_presence_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // An older settings file, without `discord_presence`.
        std::fs::write(
            &path,
            r#"{"online": true, "theme": "dark", "volume": 0.5, "auto_scan": true,
                "auto_update": false}"#,
        )
        .unwrap();
        let (settings, warning) = Settings::load(&path);
        assert_eq!(warning, None);
        assert!(settings.discord_presence);
        assert!(!settings.auto_update);
        assert!(Settings::default().discord_presence, "on by default");
    }

    #[test]
    fn a_folder_in_place_of_the_file_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, warning) = Settings::load(dir.path());
        assert_eq!(settings, Settings::default());
        assert!(warning.is_some());
        assert!(Settings::default().save(dir.path()).is_err());
    }

    #[test]
    fn paths_in_a_folder() {
        let paths = AppPaths::in_folder(Path::new("/tmp/x"));
        assert_eq!(
            paths.settings_file,
            Some(PathBuf::from("/tmp/x/settings.json"))
        );
        assert_eq!(
            paths.cache_file,
            Some(PathBuf::from("/tmp/x/library-cache.json"))
        );
        assert_eq!(paths.queue_file, Some(PathBuf::from("/tmp/x/queue.json")));
        assert_eq!(paths.window_file, Some(PathBuf::from("/tmp/x/window.ron")));
        assert_eq!(paths.cache_folder(), Some(Path::new("/tmp/x")));
    }
}
