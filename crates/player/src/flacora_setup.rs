//! Flacora's data folder, made ready before Flacora loads it: the standalone Flacora's data
//! copied in on the first start, settings that put downloads in RustMusic's music folder, and
//! the extensions that come with RustMusic, installed once and updated with it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use flacora::extensions::{self, Manifest};
use flacora::output::{Folders, Layout};
use flacora::store::{self, Paths, Settings};

/// The extension packages built into the program: each file name with its bytes.
pub type BundledExtensions = &'static [(&'static str, &'static [u8])];

/// Flacora's settings file in its data folder (`store::Paths` keeps its name private).
const SETTINGS_FILE: &str = "settings.json";
/// Flacora's lock file: never copied, a copy would only be a stale file.
const LOCK_FILE: &str = ".flacora.lock";
/// The bundled packages already offered, by file name, so that an extension removed by hand
/// is not installed again at the next start.
const OFFERED_FILE: &str = "bundled-extensions.json";

/// What [`prepare`] works on.
#[derive(Debug, Clone)]
pub struct Setup {
    /// Flacora's data folder.
    pub home: PathBuf,
    /// The standalone Flacora's data folder, copied into `home` when `home` does not exist.
    pub import: Option<PathBuf>,
    /// The packages to install, or to update what is installed with.
    pub bundled: BundledExtensions,
    /// RustMusic's music folder, where downloads go by default.
    pub music_folder: Option<PathBuf>,
}

/// Copies the standalone Flacora's data into `home` when `home` does not exist yet, writes
/// settings that put downloads in RustMusic's music folder when there are none, then installs
/// the bundled packages that were never offered (see [`install_bundled`]). Each failure is logged and the rest goes on: Flacora then starts with what is
/// there.
pub fn prepare(setup: &Setup) {
    if let Some(import) = &setup.import {
        import_folder(import, &setup.home);
    }
    let paths = Paths {
        root: setup.home.clone(),
    };
    write_default_settings(&paths, setup.music_folder.as_deref());
    install_bundled(&paths, setup.bundled);
    settle_renames(&paths);
}

/// Copies `from` to `to` when `to` does not exist: into a hidden folder next to it first, so
/// that a copy cut short is never taken for Flacora's data.
fn import_folder(from: &Path, to: &Path) {
    if to.exists() || !from.is_dir() || from == to {
        return;
    }
    let Some(parent) = to.parent() else {
        return;
    };
    let partial = parent.join(".flacora-import");
    let _ = fs::remove_dir_all(&partial);
    let result = fs::create_dir_all(parent)
        .and_then(|()| copy_folder(from, &partial))
        .and_then(|()| fs::rename(&partial, to));
    match result {
        Ok(()) => log::info!(
            "copied Flacora's data from {} to {}",
            from.display(),
            to.display()
        ),
        Err(error) => {
            let _ = fs::remove_dir_all(&partial);
            log::warn!(
                "cannot copy Flacora's data from {}: {error}",
                from.display()
            );
        }
    }
}

/// Copies a folder and everything in it, except Flacora's lock file and the folders of
/// installs that were cut short.
fn copy_folder(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == LOCK_FILE || name.to_string_lossy().starts_with(".import-") {
            continue;
        }
        let kind = entry.file_type()?;
        let target = to.join(&name);
        if kind.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)?;
        } else if kind.is_symlink() {
            copy_link(&entry.path(), &target)?;
        }
    }
    Ok(())
}

/// A symbolic link stays a link (the app bundles of macOS helpers are full of them).
#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(from)?, to)
}

/// Links are left out on Windows, where Flacora makes none.
#[cfg(not(unix))]
fn copy_link(_from: &Path, _to: &Path) -> io::Result<()> {
    Ok(())
}

/// Settings that put downloads in RustMusic's music folder ("Use RustMusic's Music Folder"
/// on), written only when Flacora has no settings yet. Without a music folder, downloads go
/// to Flacora's usual folder until one is chosen.
fn write_default_settings(paths: &Paths, music_folder: Option<&Path>) {
    if paths.root.join(SETTINGS_FILE).exists() {
        return;
    }
    let mut settings = Settings {
        use_music_folder: true,
        // A folder per artist with a folder per album in it, as a music folder is kept.
        layout: Layout {
            folders: Folders::ArtistAlbum,
            ..Layout::default()
        },
        ..Settings::default()
    };
    if let Some(folder) = music_folder {
        settings.output = folder.to_path_buf();
    }
    if let Err(error) = store::save_settings(paths, &settings) {
        log::warn!("cannot write Flacora's first settings: {error}");
    }
}

/// Installs each bundled package that was never offered, and remembers it as offered. It
/// replaces an older version of its extension, also one from before the extension was renamed,
/// but never a newer one. A package that fails is tried again at the next start (its extension
/// may be in use in another window). An extension removed by hand stays removed when a new
/// version comes. Several packages are unpacked at once.
fn install_bundled(paths: &Paths, bundled: BundledExtensions) {
    if bundled.is_empty() {
        return;
    }
    let offered_file = paths.root.join(OFFERED_FILE);
    let mut offered: BTreeSet<String> = fs::read_to_string(&offered_file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let known: BTreeSet<String> = offered
        .iter()
        .filter_map(|name| package_id(name))
        .map(str::to_owned)
        .collect();
    let mut installed = BTreeMap::new();
    let mut foreign = BTreeSet::new();
    for extension in store::load_installed(paths) {
        if extension.is_for_another_system() {
            foreign.insert(extension.manifest.id.clone());
        }
        installed.insert(extension.manifest.id, extension.manifest.version);
    }
    let mut changed = false;
    let mut wanted_packages = Vec::new();
    for (name, bytes) in bundled {
        let id = package_id(name).unwrap_or_default();
        if offered.contains(*name) && !foreign.contains(id) {
            continue;
        }
        let former = extensions::former_id(id).filter(|former| installed.contains_key(*former));
        let wanted = match installed.get(id) {
            Some(version) => package_version(name).is_some_and(|new| {
                extensions::is_newer(new, version) || (foreign.contains(id) && new == version)
            }),
            None => {
                let offered_before = known.contains(id)
                    || extensions::former_id(id).is_some_and(|former| known.contains(former));
                former.is_some() || !offered_before
            }
        };
        if wanted {
            wanted_packages.push((*name, *bytes));
        } else {
            changed |= offered.insert((*name).to_owned());
        }
    }
    for name in install_packages(paths, &wanted_packages) {
        changed |= offered.insert(name.to_owned());
    }
    if changed {
        let written = serde_json::to_string_pretty(&offered)
            .map_err(io::Error::other)
            .and_then(|text| fs::write(&offered_file, text));
        if let Err(error) = written {
            log::warn!("cannot write {}: {error}", offered_file.display());
        }
    }
}

/// Finishes what a rename leaves to do, at every start, so that one cut short is made good at
/// the next: the choices made for the former name go to the new one, and an extension
/// installed under both names keeps the new one only.
fn settle_renames(paths: &Paths) {
    let installed: Vec<Manifest> = store::load_installed(paths)
        .into_iter()
        .map(|installed| installed.manifest)
        .collect();
    let mut settings = store::load_settings(paths);
    let chosen = settings.chosen_extensions();
    let mut renamed = false;
    for manifest in &installed {
        for former in installed
            .iter()
            .filter(|other| manifest.replaces(&other.id))
        {
            if let Err(error) = store::remove(paths, &former.id) {
                log::warn!("{error}");
            }
        }
        for former in chosen.iter().filter(|id| manifest.replaces(id)) {
            renamed |= settings.rename_extension(former, &manifest.id);
        }
    }
    if renamed && let Err(error) = store::save_settings(paths, &settings) {
        log::warn!("cannot keep the choices made for renamed extensions: {error}");
    }
}

/// How many packages are unpacked at once: each holds some 40 MB of memory meanwhile.
const UNPACKED_AT_ONCE: usize = 4;

/// Installs the packages, several at once, and returns the names of those that went in.
fn install_packages<'a>(paths: &Paths, packages: &[(&'a str, &[u8])]) -> Vec<&'a str> {
    let next = AtomicUsize::new(0);
    let install = || {
        let mut done = Vec::new();
        while let Some((name, bytes)) = packages.get(next.fetch_add(1, Ordering::Relaxed)) {
            match store::install_bytes(paths, bytes, |_| true) {
                Ok(_) => {
                    log::info!("installed the bundled extension {name}");
                    done.push(*name);
                }
                Err(error) => {
                    log::warn!("cannot install the bundled extension {name}: {error}");
                }
            }
        }
        done
    };
    let threads = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(UNPACKED_AT_ONCE)
        .min(packages.len());
    thread::scope(|scope| {
        let workers: Vec<_> = (1..threads).map(|_| scope.spawn(install)).collect();
        let mut done = install();
        for worker in workers {
            done.extend(worker.join().unwrap_or_default());
        }
        done
    })
}

/// The extension a package file is named after: `tidal-web-1.0.3.fext` holds `tidal-web`.
fn package_id(name: &str) -> Option<&str> {
    split_package_name(name).map(|(id, _)| id)
}

/// The version in a package's file name.
fn package_version(name: &str) -> Option<&str> {
    split_package_name(name).map(|(_, version)| version)
}

fn split_package_name(name: &str) -> Option<(&str, &str)> {
    let (id, version) = name.strip_suffix(".fext")?.rsplit_once('-')?;
    version
        .starts_with(|character: char| character.is_ascii_digit())
        .then_some((id, version))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(home: &Path) -> Setup {
        Setup {
            home: home.to_path_buf(),
            import: None,
            bundled: &[],
            music_folder: None,
        }
    }

    #[test]
    fn package_files_are_named_after_their_extension() {
        assert_eq!(package_id("tidal-web-1.0.3.fext"), Some("tidal-web"));
        assert_eq!(package_id("cyan-dl-1.0.2.fext"), Some("cyan-dl"));
        assert_eq!(package_id("zarz-1.0.0.fext"), Some("zarz"));
        assert_eq!(package_version("cyan-dl-1.0.2.fext"), Some("1.0.2"));
        assert_eq!(package_id("notes.txt"), None);
        assert_eq!(package_id("no-version.fext"), None);
    }

    #[test]
    fn the_first_start_copies_the_standalone_flacora_data() {
        let work = tempfile::tempdir().unwrap();
        let old = work.path().join("Flacora");
        fs::create_dir_all(old.join("extensions/tidal-web")).unwrap();
        fs::write(old.join("extensions/tidal-web/extension.json"), "{}").unwrap();
        fs::write(old.join("history.json"), "[]").unwrap();
        fs::write(old.join(LOCK_FILE), "").unwrap();
        fs::create_dir_all(old.join("extensions/.import-cut-short")).unwrap();
        let home = work.path().join("RustMusic/flacora");

        // The copy alone: saving settings afterwards makes a lock file of Flacora's own.
        import_folder(&old, &home);

        assert!(home.join("extensions/tidal-web/extension.json").is_file());
        assert!(home.join("history.json").is_file());
        assert!(!home.join(LOCK_FILE).exists());
        assert!(!home.join("extensions/.import-cut-short").exists());
        assert!(!work.path().join("RustMusic/.flacora-import").exists());
        assert!(old.join("history.json").is_file(), "the original stays");
    }

    #[test]
    fn nothing_is_copied_once_rustmusic_has_flacora_data() {
        let work = tempfile::tempdir().unwrap();
        let old = work.path().join("Flacora");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("history.json"), "[]").unwrap();
        // Not `flacora`: Windows and macOS take it for the same folder as `Flacora`.
        let home = work.path().join("rustmusic-flacora");
        fs::create_dir_all(&home).unwrap();

        prepare(&Setup {
            import: Some(old),
            ..setup(&home)
        });

        assert!(!home.join("history.json").exists());
    }

    #[test]
    fn downloads_go_to_the_music_folder_by_default() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("flacora");
        let music = work.path().join("Music");

        prepare(&Setup {
            music_folder: Some(music.clone()),
            ..setup(&home)
        });

        let settings = store::load_settings(&Paths { root: home });
        assert!(settings.use_music_folder);
        assert_eq!(settings.output, music);
        // And into a folder per artist and album.
        assert_eq!(settings.layout.folders, Folders::ArtistAlbum);
    }

    #[test]
    fn settings_that_exist_are_kept() {
        let work = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: work.path().join("flacora"),
        };
        let mine = Settings {
            output: work.path().join("Elsewhere"),
            ..Settings::default()
        };
        store::save_settings(&paths, &mine).unwrap();

        prepare(&Setup {
            music_folder: Some(work.path().join("Music")),
            ..setup(&paths.root)
        });

        let settings = store::load_settings(&paths);
        assert!(!settings.use_music_folder);
        assert_eq!(settings.output, work.path().join("Elsewhere"));
    }

    #[test]
    fn a_package_that_fails_is_tried_again() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("flacora");
        let bundled: BundledExtensions = &[("broken-1.0.0.fext", b"not a package")];

        prepare(&Setup {
            bundled,
            ..setup(&home)
        });

        assert!(!home.join(OFFERED_FILE).exists(), "not taken for installed");
        assert!(store::load_installed(&Paths { root: home.clone() }).is_empty());
        // No folder of the attempt is left behind.
        let leftovers: Vec<_> = fs::read_dir(&home)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".bundled-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    /// Every package of `vendor/extensions` installs on this system. Slow (it unpacks them
    /// all): `cargo test -p rustmusic --lib every_bundled_package -- --ignored`.
    #[test]
    #[ignore = "unpacks every bundled package"]
    fn every_bundled_package_installs_here() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/extensions");
        let mut packages: Vec<(&'static str, &'static [u8])> = Vec::new();
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path
                .extension()
                .is_some_and(|extension| extension == "fext")
            {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                let bytes = fs::read(&path).unwrap();
                packages.push((
                    Box::leak(name.into_boxed_str()),
                    Box::leak(bytes.into_boxed_slice()),
                ));
            }
        }
        let bundled: BundledExtensions = Box::leak(packages.into_boxed_slice());
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("flacora");

        prepare(&Setup {
            bundled,
            ..setup(&home)
        });

        let installed: BTreeSet<String> = store::load_installed(&Paths { root: home })
            .into_iter()
            .map(|installed| installed.manifest.id)
            .collect();
        let missing: Vec<&str> = bundled
            .iter()
            .filter_map(|(name, _)| package_id(name))
            .filter(|id| !installed.contains(*id))
            .collect();
        assert!(
            missing.is_empty(),
            "not installed: {missing:?} (installed: {installed:?})"
        );
    }

    /// An installed extension as a start finds it: only its manifest matters here.
    fn installed_before(home: &Path, id: &str, version: &str) {
        let folder = home.join("extensions").join(id);
        fs::create_dir_all(&folder).unwrap();
        let manifest = serde_json::json!({
            "id": id, "name": id, "version": version, "kind": "downloader",
            "description": "example.com", "services": ["Tidal"], "hosts": ["tidal.com"],
            "executable": {}, "args": ["{url}"],
        });
        fs::write(folder.join("extension.json"), manifest.to_string()).unwrap();
    }

    fn versions(home: &Path) -> Vec<(String, String)> {
        store::load_installed(&Paths {
            root: home.to_path_buf(),
        })
        .into_iter()
        .map(|installed| (installed.manifest.id, installed.manifest.version))
        .collect()
    }

    fn bundled(names: &[&'static str]) -> BundledExtensions {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/extensions");
        let packages: Vec<(&'static str, &'static [u8])> = names
            .iter()
            .map(|name| {
                let bytes = fs::read(folder.join(name)).unwrap();
                (*name, &*Box::leak(bytes.into_boxed_slice()))
            })
            .collect();
        Box::leak(packages.into_boxed_slice())
    }

    fn pair(id: &str, version: &str) -> (String, String) {
        (id.to_owned(), version.to_owned())
    }

    /// What 0.1.0 installed is replaced by the new packages, under their new names, and the
    /// choices and the data go with them.
    #[test]
    fn a_new_version_updates_what_an_older_one_installed() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("flacora");
        installed_before(&home, "lucida", "1.0.4");
        installed_before(&home, "musicbrainz", "1.0.1");
        fs::create_dir_all(home.join("data/lucida")).unwrap();
        fs::write(home.join("data/lucida/session"), "kept").unwrap();
        fs::write(
            home.join(OFFERED_FILE),
            r#"["lucida-1.0.4.fext", "musicbrainz-1.0.1.fext"]"#,
        )
        .unwrap();
        let paths = Paths { root: home.clone() };
        let mut settings = Settings::default();
        settings.preferred.insert("tidal".into(), "lucida".into());
        settings
            .options
            .insert("lucida/quality".into(), "cd".into());
        store::save_settings(&paths, &settings).unwrap();

        prepare(&Setup {
            bundled: bundled(&["athena-1.0.10.fext", "musicbrainz-1.0.3.fext"]),
            ..setup(&home)
        });

        let mut found = versions(&home);
        found.sort();
        assert_eq!(
            found,
            [pair("athena", "1.0.10"), pair("musicbrainz", "1.0.3")]
        );
        assert!(home.join("data/athena/session").is_file());
        let settings = store::load_settings(&paths);
        assert_eq!(settings.preferred["tidal"], "athena");
        assert_eq!(settings.options["athena/quality"], "cd");
        assert!(!settings.options.contains_key("lucida/quality"));
    }

    /// The app was closed after the renamed extension was installed, before the choices moved;
    /// and an extension is there under both its names.
    #[test]
    fn a_rename_cut_short_is_finished_at_the_next_start() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("flacora");
        installed_before(&home, "hera", "1.0.6");
        installed_before(&home, "cyan-dl", "1.0.2");
        installed_before(&home, "hermes", "1.0.10");
        let paths = Paths { root: home.clone() };
        let mut settings = Settings::default();
        settings.preferred.insert("tidal".into(), "zarz".into());
        settings
            .options
            .insert("cyan-dl/quality".into(), "cd".into());
        store::save_settings(&paths, &settings).unwrap();

        prepare(&setup(&home));

        let mut found = versions(&home);
        found.sort();
        assert_eq!(found, [pair("hera", "1.0.6"), pair("hermes", "1.0.10")]);
        let settings = store::load_settings(&paths);
        assert_eq!(settings.preferred["tidal"], "hera");
        assert_eq!(settings.options["hermes/quality"], "cd");
    }

    /// A rename that this version has never heard of: the package itself says what it was.
    #[test]
    fn a_package_brings_its_former_names() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("flacora");
        installed_before(&home, "old-name", "1.0.0");
        installed_before(&home, "new-name", "1.0.1");
        let file = home.join("extensions/new-name/extension.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        manifest["legacy_fingerprints"] =
            serde_json::json!(["4128140abe217413eff46c01ec8f9a8c370131d1fab3c5742998594bd1b7a047"]);
        fs::write(&file, manifest.to_string()).unwrap();
        let paths = Paths { root: home.clone() };
        let mut settings = Settings::default();
        settings.preferred.insert("tidal".into(), "old-name".into());
        store::save_settings(&paths, &settings).unwrap();

        prepare(&setup(&home));

        assert_eq!(versions(&home), [pair("new-name", "1.0.1")]);
        assert_eq!(store::load_settings(&paths).preferred["tidal"], "new-name");
    }

    #[test]
    fn a_new_version_leaves_removed_and_newer_extensions_alone() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("flacora");
        // Lucida and LRCLIB were removed by hand, MusicBrainz was updated by hand.
        installed_before(&home, "musicbrainz", "2.0.0");
        fs::write(
            home.join(OFFERED_FILE),
            r#"["lucida-1.0.4.fext", "lrclib-1.0.1.fext", "musicbrainz-1.0.1.fext"]"#,
        )
        .unwrap();

        prepare(&Setup {
            bundled: bundled(&[
                "athena-1.0.10.fext",
                "lrclib-1.0.3.fext",
                "musicbrainz-1.0.3.fext",
            ]),
            ..setup(&home)
        });

        assert_eq!(versions(&home), [pair("musicbrainz", "2.0.0")]);
    }

    /// One of the packages that come with RustMusic, installed as the first start does it.
    #[test]
    fn a_bundled_package_is_installed() {
        let package = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../vendor/extensions/musicbrainz-1.0.3.fext");
        let bytes: &'static [u8] = Box::leak(fs::read(&package).unwrap().into_boxed_slice());
        let bundled: BundledExtensions =
            Box::leak(vec![("musicbrainz-1.0.3.fext", bytes)].into_boxed_slice());
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("flacora");

        prepare(&Setup {
            bundled,
            ..setup(&home)
        });

        let installed = store::load_installed(&Paths { root: home.clone() });
        assert_eq!(
            installed
                .iter()
                .map(|installed| installed.manifest.id.as_str())
                .collect::<Vec<_>>(),
            ["musicbrainz"]
        );

        // Removed by hand: not installed again.
        fs::remove_dir_all(home.join("extensions/musicbrainz")).unwrap();
        prepare(&Setup {
            bundled,
            ..setup(&home)
        });
        assert!(store::load_installed(&Paths { root: home }).is_empty());
    }
}
