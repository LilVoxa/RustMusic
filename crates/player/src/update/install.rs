//! Putting a new program in place of the running one, in the folder that holds it: what is
//! replaced (the program, or the whole application bundle on macOS), the staging folder, the
//! check of the new program, the swap, and the cleanup of earlier updates.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use super::Version;

/// Name of the staging folder, next to what is replaced.
pub const STAGING_NAME: &str = ".rustmusic-update";
/// A staging folder younger than this belongs to another copy of the player that is updating:
/// longer than the longest download may take.
pub const STALE_AFTER: Duration = Duration::from_secs(3 * 60 * 60);
/// Time the new program has to answer `--version`.
pub const CHECK_TIME_LIMIT: Duration = Duration::from_secs(20);
/// Most bytes read from the new program's answer.
const MAX_ANSWER: u64 = 4096;

/// What an update replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The program file alone (Windows, Linux, and a macOS program outside a bundle).
    Executable(PathBuf),
    /// A macOS application bundle (the `.app` folder, whatever its name) and the program in it.
    Bundle { bundle: PathBuf, program: PathBuf },
}

impl Target {
    /// The file or folder that is replaced.
    pub fn item(&self) -> &Path {
        match self {
            Self::Executable(program) => program,
            Self::Bundle { bundle, .. } => bundle,
        }
    }
}

/// Where the running program is, as far as updating goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    Found(Target),
    /// macOS started the application from where it was downloaded, through a temporary
    /// read-only copy (App Translocation): it must be moved first.
    Translocated,
}

/// What is replaced for the program at `program` (a canonical path). With `macos`, a program
/// at `<Something>.app/Contents/MacOS/<name>` stands for the whole bundle, and a path through
/// `/AppTranslocation/` cannot be updated.
pub fn locate(program: &Path, macos: bool) -> Location {
    if !macos {
        return Location::Found(Target::Executable(program.to_path_buf()));
    }
    if program
        .components()
        .any(|part| part.as_os_str() == "AppTranslocation")
    {
        return Location::Translocated;
    }
    let bundle = program
        .parent()
        .filter(|folder| folder.file_name().is_some_and(|name| name == "MacOS"))
        .and_then(Path::parent)
        .filter(|folder| folder.file_name().is_some_and(|name| name == "Contents"))
        .and_then(Path::parent)
        .filter(|folder| {
            folder
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
        });
    match bundle {
        Some(bundle) => Location::Found(Target::Bundle {
            bundle: bundle.to_path_buf(),
            program: program.to_path_buf(),
        }),
        None => Location::Found(Target::Executable(program.to_path_buf())),
    }
}

/// The running program's canonical path.
pub fn running_program() -> io::Result<PathBuf> {
    dunce::canonicalize(std::env::current_exe()?)
}

/// What is added to the name of the item an update replaced, which is left next to the new
/// one until the next start: a name nobody gives their own files, since the player removes it.
pub const LEFTOVER_SUFFIX: &str = ".before-update";

/// The name an item is moved to while it is replaced: `<name>.before-update`, next to it.
pub fn old_path(item: &Path) -> PathBuf {
    let mut name: OsString = item.file_name().map(OsString::from).unwrap_or_default();
    name.push(LEFTOVER_SUFFIX);
    item.with_file_name(name)
}

/// The path without the leftover suffix, when `item`'s name ends with it (and has something
/// before it).
fn without_suffix(item: &Path) -> Option<PathBuf> {
    let name = item.file_name()?.to_str()?;
    let original = name.strip_suffix(LEFTOVER_SUFFIX)?;
    (!original.is_empty()).then(|| item.with_file_name(original))
}

/// When the running program at `program` is itself what an update left behind (an update,
/// by this copy or another one, renamed it while it ran), the new program that took its place:
/// the same path without the suffix (on macOS, the bundle `<Something>.app` for a program in
/// `<Something>.app.before-update/Contents/MacOS/`). Pure path logic; whether something is
/// there is checked by the caller. `None` for a program that was not replaced.
pub fn replaced_by(program: &Path, macos: bool) -> Option<Target> {
    if let Some(original) = without_suffix(program) {
        return Some(Target::Executable(original));
    }
    if !macos {
        return None;
    }
    let macos_folder = program
        .parent()
        .filter(|folder| folder.file_name().is_some_and(|name| name == "MacOS"))?;
    let contents = macos_folder
        .parent()
        .filter(|folder| folder.file_name().is_some_and(|name| name == "Contents"))?;
    let leftover = contents.parent()?;
    let bundle = without_suffix(leftover).filter(|bundle| {
        bundle
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
    })?;
    let program = bundle
        .join("Contents")
        .join("MacOS")
        .join(program.file_name()?);
    Some(Target::Bundle { bundle, program })
}

/// Removes the leftover of an earlier update next to `item`, if there is one. On Windows it
/// cannot be removed while an older copy of the player still runs from it.
pub fn remove_leftover(item: &Path) -> Result<(), SwapError> {
    let old = old_path(item);
    match fs::symlink_metadata(&old) {
        Ok(metadata) => remove_item(&old, &metadata).map_err(|error| {
            if is_not_writable(&error) && !cfg!(windows) {
                SwapError::NotWritable
            } else {
                SwapError::Failed(format!(
                    "{} is left from an earlier update and cannot be removed (is an older \
                     copy of RustMusic still running?): {error}",
                    old.display()
                ))
            }
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SwapError::Failed(error.to_string())),
    }
}

/// Whether an error means that the folder may not be written.
pub fn is_not_writable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    )
}

/// The staging folder of an update, removed with everything in it when dropped.
#[derive(Debug)]
pub struct Staging {
    path: PathBuf,
}

impl Staging {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Err(error) = retrying(|| fs::remove_dir_all(&self.path))
            && error.kind() != io::ErrorKind::NotFound
        {
            log::warn!("cannot remove {}: {error}", self.path.display());
        }
    }
}

/// Runs `step`, and on Windows tries again a few times when it fails: a program that has just
/// run (the check of the new version), or a file that was just written, can stay held for a
/// moment there (by the system or a virus scanner).
fn retrying(mut step: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let attempts = if cfg!(windows) { 10 } else { 1 };
    let mut result = step();
    for _ in 1..attempts {
        match &result {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                std::thread::sleep(Duration::from_millis(200));
                result = step();
            }
            _ => break,
        }
    }
    result
}

/// Why no staging folder was made.
#[derive(Debug)]
pub enum NoStaging {
    /// Another copy of the player is updating (its staging folder is less than an hour old).
    Busy,
    /// The folder may not be written.
    NotWritable,
    Failed(io::Error),
}

/// Makes the staging folder in `folder`. One less than [`STALE_AFTER`] old (at `now`) means
/// another copy is updating; an older one is left over from an update that stopped, and is
/// replaced.
pub fn prepare_staging(folder: &Path, now: SystemTime) -> Result<Staging, NoStaging> {
    let path = folder.join(STAGING_NAME);
    let classify = |error: io::Error| {
        if is_not_writable(&error) {
            NoStaging::NotWritable
        } else {
            NoStaging::Failed(error)
        }
    };
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if !is_stale(&metadata, now) {
                return Err(NoStaging::Busy);
            }
            remove_item(&path, &metadata).map_err(classify)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(classify(error)),
    }
    match fs::create_dir(&path) {
        Ok(()) => Ok(Staging { path }),
        // Another copy made it in between.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(NoStaging::Busy),
        Err(error) => Err(classify(error)),
    }
}

/// Whether a staging folder was last changed more than [`STALE_AFTER`] before `now` (a time
/// in the future counts as recent).
fn is_stale(metadata: &fs::Metadata, now: SystemTime) -> bool {
    metadata
        .modified()
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age >= STALE_AFTER)
}

/// Removes a file, a link or a whole folder (links are removed, not followed).
fn remove_item(path: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Makes the unpacked program executable (Unix).
#[cfg(unix)]
pub fn make_executable(program: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(program, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
pub fn make_executable(_program: &Path) -> io::Result<()> {
    Ok(())
}

/// Runs `<program> --version` (no shell, no window, standard output read, at most
/// `time_limit`) and checks that it prints exactly `rustmusic <expected>` and succeeds. An
/// AppImage (`appimage`) is told to unpack itself and run (`APPIMAGE_EXTRACT_AND_RUN`), so
/// the check does not depend on FUSE.
pub fn check_program(
    program: &Path,
    expected: Version,
    time_limit: Duration,
    appimage: bool,
) -> Result<(), String> {
    let mut command = Command::new(program);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if appimage {
        command.env("APPIMAGE_EXTRACT_AND_RUN", "1");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        /// `CREATE_NO_WINDOW`: no console window opens for the check.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("the new program cannot be started: {error}"))?;
    let (sender, answer) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.take(MAX_ANSWER).read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });
    }
    let deadline = Instant::now() + time_limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "the new program did not answer within {} seconds",
                    time_limit.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(error) => return Err(format!("the new program could not be checked: {error}")),
        }
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    let bytes = answer
        .recv_timeout(remaining.max(Duration::from_secs(1)))
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let line = text
        .strip_suffix('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .unwrap_or(&*text);
    let wanted = format!("rustmusic {expected}");
    if !status.success() {
        return Err(format!("the new program failed its check ({status})"));
    }
    if line != wanted {
        return Err(format!(
            "the new program says {line:?} instead of {wanted:?}"
        ));
    }
    Ok(())
}

/// Why the swap failed.
#[derive(Debug)]
pub enum SwapError {
    /// The folder may not be written; nothing was changed.
    NotWritable,
    /// The swap failed; the old item is back in place (unless said otherwise).
    Failed(String),
}

/// Puts `new` in place of `current`: `current` is renamed to `<name>.before-update`, then
/// `new` is renamed to `current`; when that fails, the old one is renamed back. Both are in the
/// same folder (so on the same volume). The running program is renamed, never written over
/// (which Windows does not allow). An item left by an earlier update is removed first.
pub fn swap(current: &Path, new: &Path) -> Result<(), SwapError> {
    let old = old_path(current);
    remove_leftover(current)?;
    if let Err(error) = fs::rename(current, &old) {
        return Err(if is_not_writable(&error) {
            SwapError::NotWritable
        } else {
            SwapError::Failed(format!(
                "{} cannot be moved aside: {error}",
                current.display()
            ))
        });
    }
    if let Err(error) = retrying(|| fs::rename(new, current)) {
        return Err(match retrying(|| fs::rename(&old, current)) {
            Ok(()) => SwapError::Failed(format!("the new version cannot be put in place: {error}")),
            Err(back) => {
                log::error!(
                    "cannot put {} back to {}: {back}",
                    old.display(),
                    current.display()
                );
                SwapError::Failed(format!(
                    "the new version cannot be put in place ({error}), and the old one could \
                     not be put back: it is at {}",
                    old.display()
                ))
            }
        });
    }
    Ok(())
}

/// Removes what earlier updates left next to `item`: its `.before-update` copy, and a staging folder
/// more than [`STALE_AFTER`] old (at `now`). Returns what was removed. Errors are only logged.
pub fn clean_leftovers(item: &Path, now: SystemTime) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let old = old_path(item);
    if let Ok(metadata) = fs::symlink_metadata(&old) {
        match remove_item(&old, &metadata) {
            Ok(()) => removed.push(old),
            Err(error) => log::info!("cannot remove {} yet: {error}", old.display()),
        }
    }
    if let Some(folder) = item.parent() {
        let staging = folder.join(STAGING_NAME);
        if let Ok(metadata) = fs::symlink_metadata(&staging)
            && is_stale(&metadata, now)
        {
            match remove_item(&staging, &metadata) {
                Ok(()) => removed.push(staging),
                Err(error) => log::info!("cannot remove {}: {error}", staging.display()),
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_in_a_bundle_stands_for_the_bundle_on_macos() {
        let program = Path::new("/Applications/My Music.app/Contents/MacOS/rustmusic");
        assert_eq!(
            locate(program, true),
            Location::Found(Target::Bundle {
                bundle: PathBuf::from("/Applications/My Music.app"),
                program: program.to_path_buf(),
            })
        );
        // Another system, or no bundle around it: the program alone.
        assert_eq!(
            locate(program, false),
            Location::Found(Target::Executable(program.to_path_buf()))
        );
        for bare in [
            "/usr/local/bin/rustmusic",
            "/Users/me/RustMusic/rustmusic",
            "/Applications/RustMusic.app/Contents/Resources/rustmusic",
            "/Applications/RustMusic/Contents/MacOS/rustmusic",
            "/Applications/RustMusic.app/MacOS/rustmusic",
        ] {
            assert_eq!(
                locate(Path::new(bare), true),
                Location::Found(Target::Executable(PathBuf::from(bare))),
                "{bare}"
            );
        }
        let target = Target::Bundle {
            bundle: PathBuf::from("/A/Check.app"),
            program: PathBuf::from("/A/Check.app/Contents/MacOS/rustmusic"),
        };
        assert_eq!(target.item(), Path::new("/A/Check.app"));
    }

    #[test]
    fn a_translocated_app_is_not_updated() {
        let program = Path::new(
            "/private/var/folders/xy/T/AppTranslocation/1234-ABCD/d/RustMusic.app/Contents/MacOS/rustmusic",
        );
        assert_eq!(locate(program, true), Location::Translocated);
        assert!(matches!(locate(program, false), Location::Found(_)));
    }

    #[test]
    fn the_old_copy_is_named_after_the_item() {
        assert_eq!(
            old_path(Path::new("/a/rustmusic.exe")),
            PathBuf::from("/a/rustmusic.exe.before-update")
        );
        assert_eq!(
            old_path(Path::new("/a/Check.app")),
            PathBuf::from("/a/Check.app.before-update")
        );
    }

    #[test]
    fn the_swap_puts_the_new_program_in_place_and_keeps_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("rustmusic");
        let new = dir.path().join(STAGING_NAME).join("rustmusic");
        fs::write(&current, b"old").unwrap();
        fs::create_dir(dir.path().join(STAGING_NAME)).unwrap();
        fs::write(&new, b"new").unwrap();
        // A leftover of an earlier update is replaced.
        fs::write(old_path(&current), b"older").unwrap();
        swap(&current, &new).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"new");
        assert_eq!(fs::read(old_path(&current)).unwrap(), b"old");
        assert!(!new.exists());
    }

    #[test]
    fn a_failed_swap_puts_the_old_program_back() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("rustmusic");
        fs::write(&current, b"old").unwrap();
        // The new program is missing: the second rename fails.
        let result = swap(&current, &dir.path().join("missing"));
        assert!(matches!(result, Err(SwapError::Failed(_))), "{result:?}");
        assert_eq!(fs::read(&current).unwrap(), b"old");
        assert!(!old_path(&current).exists());
    }

    #[test]
    fn a_bundle_is_swapped_as_a_whole_and_keeps_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Check.app");
        fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        fs::write(bundle.join("Contents/MacOS/rustmusic"), b"old").unwrap();
        fs::write(bundle.join("Contents/Info.plist"), b"old plist").unwrap();
        let new = dir.path().join(STAGING_NAME).join("new/RustMusic.app");
        fs::create_dir_all(new.join("Contents/MacOS")).unwrap();
        fs::write(new.join("Contents/MacOS/rustmusic"), b"new").unwrap();
        fs::write(new.join("Contents/Info.plist"), b"new plist").unwrap();
        let Location::Found(target) = locate(&bundle.join("Contents/MacOS/rustmusic"), true) else {
            panic!("not found");
        };
        assert_eq!(target.item(), bundle);
        swap(target.item(), &new).unwrap();
        assert_eq!(
            fs::read(bundle.join("Contents/MacOS/rustmusic")).unwrap(),
            b"new"
        );
        assert_eq!(
            fs::read(bundle.join("Contents/Info.plist")).unwrap(),
            b"new plist"
        );
        assert!(!dir.path().join("RustMusic.app").exists());
        let old = old_path(&bundle);
        assert_eq!(
            fs::read(old.join("Contents/Info.plist")).unwrap(),
            b"old plist"
        );

        // The next start removes the old bundle.
        let removed = clean_leftovers(&bundle, SystemTime::now());
        assert_eq!(removed, std::slice::from_ref(&old));
        assert!(!old.exists());
        assert!(bundle.join("Contents/MacOS/rustmusic").exists());
    }

    #[test]
    fn a_young_staging_folder_means_another_update_is_running() {
        let dir = tempfile::tempdir().unwrap();
        let staging = prepare_staging(dir.path(), SystemTime::now()).unwrap();
        assert_eq!(staging.path(), dir.path().join(STAGING_NAME));
        fs::write(staging.path().join("download"), b"part").unwrap();
        // A second copy, now and half an hour later: it does nothing.
        assert!(matches!(
            prepare_staging(dir.path(), SystemTime::now()),
            Err(NoStaging::Busy)
        ));
        assert!(matches!(
            prepare_staging(dir.path(), SystemTime::now() + STALE_AFTER / 2),
            Err(NoStaging::Busy)
        ));
        assert!(staging.path().join("download").exists());
        // Dropping it removes it with what is inside.
        let path = staging.path().to_path_buf();
        drop(staging);
        assert!(!path.exists());
    }

    #[test]
    fn an_old_staging_folder_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STAGING_NAME);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("stale"), b"x").unwrap();
        let later = SystemTime::now() + 2 * STALE_AFTER;
        let staging = prepare_staging(dir.path(), later).unwrap();
        assert_eq!(staging.path(), path);
        assert!(!path.join("stale").exists());
        // A file with that name is replaced as well.
        drop(staging);
        fs::write(&path, b"x").unwrap();
        let staging = prepare_staging(dir.path(), later).unwrap();
        assert!(staging.path().is_dir());
    }

    #[test]
    fn leftovers_are_cleaned_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("rustmusic");
        fs::write(&program, b"new").unwrap();
        fs::write(old_path(&program), b"old").unwrap();
        let staging = dir.path().join(STAGING_NAME);
        fs::create_dir(&staging).unwrap();
        // A recent staging folder is left alone (another copy may be updating).
        let removed = clean_leftovers(&program, SystemTime::now());
        assert_eq!(removed, [old_path(&program)]);
        assert!(staging.exists());
        assert!(program.exists());
        // An old one is removed.
        let removed = clean_leftovers(&program, SystemTime::now() + 2 * STALE_AFTER);
        assert_eq!(removed, std::slice::from_ref(&staging));
        assert!(!staging.exists());
        // Nothing left: nothing to do.
        assert!(clean_leftovers(&program, SystemTime::now()).is_empty());
        // Other files next to the program are never touched.
        fs::write(dir.path().join("rustmusic-server"), b"server").unwrap();
        clean_leftovers(&program, SystemTime::now() + 2 * STALE_AFTER);
        assert!(dir.path().join("rustmusic-server").exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_check_runs_the_program_and_reads_its_answer() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let version = Version::new(9, 9, 9);
        let good = script(
            "good",
            r#"[ "$1" = "--version" ] && echo "rustmusic 9.9.9""#,
        );
        check_program(&good, version, CHECK_TIME_LIMIT, false).unwrap();
        // An AppImage is told to unpack itself rather than to need FUSE.
        let unpacking = script(
            "unpacking",
            r#"[ "$APPIMAGE_EXTRACT_AND_RUN" = 1 ] && echo "rustmusic 9.9.9""#,
        );
        check_program(&unpacking, version, CHECK_TIME_LIMIT, true).unwrap();
        assert!(check_program(&unpacking, version, CHECK_TIME_LIMIT, false).is_err());
        let wrong = script("wrong", "echo rustmusic 9.9.8");
        assert!(check_program(&wrong, version, CHECK_TIME_LIMIT, true).is_err());
        let extra = script("extra", "echo rustmusic 9.9.9; echo more");
        assert!(check_program(&extra, version, CHECK_TIME_LIMIT, false).is_err());
        let failing = script("failing", "echo rustmusic 9.9.9; exit 3");
        assert!(check_program(&failing, version, CHECK_TIME_LIMIT, false).is_err());
        let slow = script("slow", "sleep 30");
        let started = Instant::now();
        let error = check_program(&slow, version, Duration::from_millis(300), false).unwrap_err();
        assert!(error.contains("did not answer"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(
            check_program(
                &dir.path().join("missing"),
                version,
                CHECK_TIME_LIMIT,
                false
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod leftover_tests {
    use super::*;

    #[test]
    fn a_program_named_as_a_leftover_was_replaced_by_the_one_without_the_suffix() {
        for macos in [false, true] {
            assert_eq!(
                replaced_by(Path::new("/opt/rm/rustmusic.before-update"), macos),
                Some(Target::Executable(PathBuf::from("/opt/rm/rustmusic")))
            );
            assert_eq!(
                replaced_by(Path::new("C:/RustMusic/rustmusic.exe.before-update"), macos),
                Some(Target::Executable(PathBuf::from(
                    "C:/RustMusic/rustmusic.exe"
                )))
            );
            for program in [
                "/opt/rm/rustmusic",
                "/opt/rm/.before-update",
                "/opt/rm/rustmusic.before-update.txt",
                "/opt/rm/rustmusic.old",
                "/opt/rm.before-update/rustmusic",
            ] {
                assert_eq!(replaced_by(Path::new(program), macos), None, "{program}");
            }
        }
        // On macOS, a program inside a bundle that was replaced: the new bundle.
        let inside = Path::new("/Applications/My Music.app.before-update/Contents/MacOS/rustmusic");
        assert_eq!(
            replaced_by(inside, true),
            Some(Target::Bundle {
                bundle: PathBuf::from("/Applications/My Music.app"),
                program: PathBuf::from("/Applications/My Music.app/Contents/MacOS/rustmusic"),
            })
        );
        assert_eq!(replaced_by(inside, false), None);
        assert_eq!(
            replaced_by(
                Path::new("/Applications/My Music.app/Contents/MacOS/rustmusic"),
                true
            ),
            None
        );
        assert_eq!(
            replaced_by(
                Path::new("/A/Folder.before-update/Contents/MacOS/rustmusic"),
                true
            ),
            None,
            "not a bundle"
        );
        // A leftover is never taken for something to update.
        assert_eq!(
            replaced_by(&old_path(Path::new("/opt/rm/rustmusic")), false),
            Some(Target::Executable(PathBuf::from("/opt/rm/rustmusic")))
        );
    }

    #[test]
    fn a_leftover_is_removed_before_anything_is_downloaded() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("rustmusic");
        fs::write(&program, b"running").unwrap();
        // Nothing to remove.
        remove_leftover(&program).unwrap();
        fs::write(old_path(&program), b"older").unwrap();
        remove_leftover(&program).unwrap();
        assert!(!old_path(&program).exists());
        // A bundle left behind is removed whole.
        let bundle = dir.path().join("Check.app");
        fs::create_dir_all(old_path(&bundle).join("Contents/MacOS")).unwrap();
        fs::write(old_path(&bundle).join("Contents/MacOS/rustmusic"), b"x").unwrap();
        remove_leftover(&bundle).unwrap();
        assert!(!old_path(&bundle).exists());
        assert_eq!(fs::read(&program).unwrap(), b"running");
    }
}
