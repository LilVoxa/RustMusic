//! The update from start to end: a copy of the built player, in a temporary folder, is run
//! with `--update` against a fake GitHub, through the test variables that only builds with
//! the `update-test-hooks` feature read. The new version in the fake releases is the small
//! test program `rustmusic-update-test-program`, which answers `rustmusic 9.9.9`, packed as
//! each system's release file: the program itself on Windows, an AppImage on Linux (the test
//! program with the AppImage marker, which the copy, told that it runs from an AppImage,
//! replaces), and a real disk image made with `hdiutil` on macOS.
//!
//! On Windows, the copy that runs replaces its own `.exe` while it runs: this is the proof
//! that a running program is renamed, never written over.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use rustmusic_player::update::{
    APPIMAGE_MAGIC, Build, LEFTOVER_SUFFIX, Package, REPOSITORY_ID, STAGING_NAME, clean_leftovers,
    old_path, this_build,
};
use sha2::{Digest, Sha256};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const PLAYER: &str = env!("CARGO_BIN_EXE_rustmusic");
const NEW_PROGRAM: &str = env!("CARGO_BIN_EXE_rustmusic-update-test-program");
const RUNNING: &str = env!("CARGO_PKG_VERSION");

/// The program's file name on this system.
fn program_name() -> &'static str {
    if cfg!(windows) {
        "rustmusic.exe"
    } else {
        "rustmusic"
    }
}

/// The build whose release file the fake releases hold.
fn build() -> Build {
    this_build().unwrap_or(Build::LINUX_X64)
}

/// Whether this build's copies are AppImages.
fn appimages() -> bool {
    build().package == Package::AppImage
}

/// `bytes` with the AppImage marker at byte 8 (an ELF program still runs with it).
fn as_appimage(mut bytes: Vec<u8>) -> Vec<u8> {
    bytes[8..11].copy_from_slice(&APPIMAGE_MAGIC);
    bytes
}

/// Variables given to the program that is run.
type Variables = Vec<(String, String)>;

/// A folder with a copy of the player, and files that must never be touched. On Linux, the
/// copy is an AppImage: the file `RustMusic.AppImage` is what an update replaces, and the
/// program that runs is a copy of the player in another folder, as if the AppImage were
/// mounted there (`APPDIR`).
struct Installed {
    _dir: tempfile::TempDir,
    /// What an update replaces (the program, or the AppImage).
    item: PathBuf,
    /// The program that is run.
    run: PathBuf,
    /// The variables that say where the AppImage is.
    env: Variables,
    sum: String,
}

impl Installed {
    fn new() -> Self {
        Self::with_appimage(appimages())
    }

    fn with_appimage(appimage: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let folder = root.join("RustMusic");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("README.md"), b"readme").unwrap();
        std::fs::write(folder.join("rustmusic-server"), b"server").unwrap();
        let (item, run, env) = if appimage {
            let item = folder.join("RustMusic.AppImage");
            std::fs::write(&item, as_appimage(std::fs::read(PLAYER).unwrap())).unwrap();
            make_executable(&item);
            let mount = root.join("mount");
            std::fs::create_dir_all(mount.join("usr/bin")).unwrap();
            let run = mount.join("usr/bin/rustmusic");
            std::fs::copy(PLAYER, &run).unwrap();
            let env = vec![
                ("APPIMAGE".to_owned(), item.display().to_string()),
                ("APPDIR".to_owned(), mount.display().to_string()),
            ];
            (item, run, env)
        } else {
            let program = folder.join(program_name());
            std::fs::copy(PLAYER, &program).unwrap();
            (program.clone(), program, Vec::new())
        };
        let sum = file_sum(&item);
        Self {
            _dir: dir,
            item,
            run,
            env,
            sum,
        }
    }

    fn folder(&self) -> &Path {
        self.item.parent().unwrap()
    }

    /// The names in the folder of what is replaced, sorted.
    fn listing(&self) -> Vec<String> {
        listing(self.folder())
    }

    /// What is replaced is the one copied, and nothing was added next to it.
    fn assert_unchanged(&self, case: &str) {
        assert_eq!(file_sum(&self.item), self.sum, "{case}: program changed");
        let mut expected = vec![
            "README.md".to_owned(),
            self.item
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            "rustmusic-server".to_owned(),
        ];
        expected.sort();
        assert_eq!(self.listing(), expected, "{case}: leftovers");
    }

    async fn update(&self, api: &str, pretend: Option<&str>) -> (i32, String) {
        run_update(&self.run, &self.env, api, pretend).await
    }
}

fn listing(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

fn file_sum(path: &Path) -> String {
    hex(Sha256::digest(std::fs::read(path).unwrap()).as_slice())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What `program --version` prints.
fn version_of(program: &Path) -> String {
    let output = Command::new(program).arg("--version").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

/// Runs `program --update` with the fake GitHub at `api` and the variables `env`; returns the
/// exit status and what it printed.
async fn run_update(
    program: &Path,
    env: &[(String, String)],
    api: &str,
    pretend: Option<&str>,
) -> (i32, String) {
    let mut command = Command::new(program);
    command
        .arg("--update")
        .env("RUSTMUSIC_UPDATE_API", api)
        .env("RUST_LOG", "info")
        .env_remove("RUSTMUSIC_UPDATE_TOKEN")
        .env_remove("RUSTMUSIC_UPDATE_PRETEND_VERSION")
        .env_remove("APPIMAGE")
        .env_remove("APPDIR");
    for (name, value) in env {
        command.env(name, value);
    }
    if let Some(version) = pretend {
        command.env("RUSTMUSIC_UPDATE_PRETEND_VERSION", version);
    }
    let output = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.code().unwrap(), text)
}

/// A disk image made with `hdiutil`, as the release workflow makes it: `RustMusic.app` with
/// `program` as its program and an `Info.plist` saying `plist`, and a link to /Applications.
#[cfg(target_os = "macos")]
fn disk_image(program: &[u8], plist: &[u8]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let content = dir.path().join("content");
    let contents = content.join("RustMusic.app/Contents");
    std::fs::create_dir_all(contents.join("MacOS")).unwrap();
    std::fs::create_dir_all(contents.join("_CodeSignature")).unwrap();
    std::fs::write(contents.join("MacOS/rustmusic"), program).unwrap();
    make_executable(&contents.join("MacOS/rustmusic"));
    std::fs::write(contents.join("Info.plist"), plist).unwrap();
    std::fs::write(contents.join("_CodeSignature/CodeResources"), b"seal").unwrap();
    std::os::unix::fs::symlink("/Applications", content.join("Applications")).unwrap();
    let image = dir.path().join("RustMusic.dmg");
    let status = Command::new("/usr/bin/hdiutil")
        .args([
            "create",
            "-quiet",
            "-volname",
            "RustMusic",
            "-fs",
            "HFS+",
            "-format",
            "UDZO",
        ])
        .arg("-srcfolder")
        .arg(&content)
        .arg(&image)
        .status()
        .unwrap();
    assert!(status.success(), "hdiutil create: {status}");
    std::fs::read(&image).unwrap()
}

#[cfg(not(target_os = "macos"))]
fn disk_image(_program: &[u8], _plist: &[u8]) -> Vec<u8> {
    b"a disk image is only made on macOS".to_vec()
}

/// The release file of this build holding `program` as the new player (and an `Info.plist`
/// saying `plist` in the macOS bundle).
fn package(program: &[u8], plist: &[u8]) -> Vec<u8> {
    match build().package {
        Package::Executable => program.to_vec(),
        Package::AppImage => as_appimage(program.to_vec()),
        Package::DiskImage => disk_image(program, plist),
    }
}

/// A release on the fake GitHub.
struct FakeRelease {
    tag: String,
    draft: bool,
    prerelease: bool,
    /// The file's name and bytes.
    file: Option<(String, Vec<u8>)>,
    /// The size listed for the file, when not its real size.
    listed_size: Option<u64>,
    /// GitHub's digest of the file, when not the right one; `Some(None)` leaves it out.
    digest: Option<Option<String>>,
}

impl FakeRelease {
    /// A release `tag` whose file for this build holds `program`.
    fn new(tag: &str, program: &[u8]) -> Self {
        Self::with_file(tag, package(program, b"new plist"))
    }

    /// A release `tag` whose file for this build is `bytes`.
    fn with_file(tag: &str, bytes: Vec<u8>) -> Self {
        Self {
            tag: tag.to_owned(),
            draft: false,
            prerelease: false,
            file: Some((build().asset_name(tag), bytes)),
            listed_size: None,
            digest: None,
        }
    }

    /// The release with the new test program.
    fn with_new_program(tag: &str) -> Self {
        Self::new(tag, &std::fs::read(NEW_PROGRAM).unwrap())
    }

    /// Puts the release on `server`: its description and its files, each served as GitHub
    /// does (a redirect to the file host). A file for another system is listed next to it.
    async fn serve(&self, server: &MockServer) {
        let mut assets = Vec::new();
        let mut files: Vec<(u64, String, Vec<u8>)> = Vec::new();
        if let Some((name, bytes)) = &self.file {
            let digest = match &self.digest {
                Some(digest) => digest.clone(),
                None => Some(format!("sha256:{}", hex(Sha256::digest(bytes).as_slice()))),
            };
            assets.push(serde_json::json!({
                "id": 11,
                "name": name,
                "size": self.listed_size.unwrap_or(bytes.len() as u64),
                "digest": digest,
            }));
            files.push((11, name.clone(), bytes.clone()));
        }
        let other = format!("RustMusic-{}-riscv64.AppImage", self.tag);
        assets.push(serde_json::json!({
            "id": 12,
            "name": other,
            "size": 5,
            "digest": format!("sha256:{}", hex(Sha256::digest(b"other").as_slice())),
        }));
        files.push((12, other, b"other".to_vec()));
        let release = serde_json::json!({
            "tag_name": self.tag,
            "draft": self.draft,
            "prerelease": self.prerelease,
            "assets": assets,
        });
        Mock::given(method("GET"))
            .and(path(format!(
                "/repositories/{REPOSITORY_ID}/releases/latest"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(release))
            .mount(server)
            .await;
        for (id, name, bytes) in files {
            Mock::given(method("GET"))
                .and(path(format!(
                    "/repositories/{REPOSITORY_ID}/releases/assets/{id}"
                )))
                .respond_with(
                    ResponseTemplate::new(302)
                        .insert_header("location", format!("{}/download/{name}", server.uri())),
                )
                .mount(server)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/download/{name}")))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
                .mount(server)
                .await;
        }
    }
}

async fn requests(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.unwrap()
}

/// Whether anything but the release description was asked for.
async fn downloaded_anything(server: &MockServer) -> bool {
    requests(server).await.iter().any(|request| {
        let path = request.url.path();
        path.contains("/releases/assets/") || path.starts_with("/download/")
    })
}

fn header<'a>(request: &'a Request, name: &str) -> &'a str {
    request
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

/// Removes the `.before-update` copy as a normal start would (Windows may hold a program that has just
/// exited for a moment).
fn clean_up_as_at_start(program: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        clean_leftovers(program, SystemTime::now());
        if !old_path(program).exists() || Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn skip_without_build() -> bool {
    if this_build().is_none() {
        eprintln!("this build has no release file: it cannot install updates");
        return true;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newer_release_replaces_the_program() {
    if skip_without_build() {
        return;
    }
    let installed = Installed::new();
    let server = MockServer::start().await;
    let release = FakeRelease::with_new_program("9.9.9");
    let file = release.file.clone().unwrap().1;
    release.serve(&server).await;

    let (status, output) = installed.update(&server.uri(), None).await;
    assert_eq!(status, 0, "{output}");
    assert!(
        output.contains("9.9.9 is installed. Restart RustMusic to use it."),
        "{output}"
    );
    assert_eq!(version_of(&installed.item), "rustmusic 9.9.9");
    if build().package != Package::DiskImage {
        // The release file itself is now the program (or the AppImage).
        assert_eq!(std::fs::read(&installed.item).unwrap(), file);
    }
    if appimages() {
        assert!(
            output.contains("this copy runs from the AppImage"),
            "{output}"
        );
    }
    // The old program waits next to it, untouched, for the next start.
    let old = old_path(&installed.item);
    assert_eq!(file_sum(&old), installed.sum);
    if !cfg!(windows) {
        assert_eq!(version_of(&old), format!("rustmusic {RUNNING}"));
    }
    // Nothing else changed, and the staging folder is gone.
    let folder = installed.folder();
    assert_eq!(std::fs::read(folder.join("README.md")).unwrap(), b"readme");
    assert_eq!(
        std::fs::read(folder.join("rustmusic-server")).unwrap(),
        b"server"
    );
    assert!(!folder.join(STAGING_NAME).exists());

    // What was asked of GitHub, and how: the description and this build's file, nothing else.
    let requests = requests(&server).await;
    let release = requests
        .iter()
        .find(|request| request.url.path().ends_with("/releases/latest"))
        .unwrap();
    assert_eq!(header(release, "accept"), "application/vnd.github+json");
    assert_eq!(header(release, "x-github-api-version"), "2022-11-28");
    assert!(
        header(release, "user-agent").starts_with(&format!("RustMusic/{RUNNING} (")),
        "{}",
        header(release, "user-agent")
    );
    assert_eq!(header(release, "authorization"), "");
    let asset = requests
        .iter()
        .find(|request| request.url.path().ends_with("/releases/assets/11"))
        .unwrap();
    assert_eq!(header(asset, "accept"), "application/octet-stream");
    assert!(
        !requests
            .iter()
            .any(|request| request.url.path().ends_with("/releases/assets/12")),
        "the file of another system was downloaded"
    );

    // The next start removes the old program.
    clean_up_as_at_start(&installed.item);
    assert!(!old.exists());
    assert_eq!(version_of(&installed.item), "rustmusic 9.9.9");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_or_an_older_release_is_up_to_date() {
    let installed = Installed::new();
    for (tag, pretend) in [(RUNNING, None), ("0.0.9", None), ("9.9.9", Some("9.9.9"))] {
        let server = MockServer::start().await;
        FakeRelease::with_new_program(tag).serve(&server).await;
        let (status, output) = installed.update(&server.uri(), pretend).await;
        assert_eq!(status, 0, "{tag}: {output}");
        assert!(output.contains("is up to date"), "{tag}: {output}");
        assert!(!downloaded_anything(&server).await, "{tag}: downloaded");
        installed.assert_unchanged(tag);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drafts_pre_releases_and_other_tags_are_ignored() {
    let installed = Installed::new();
    let mut draft = FakeRelease::with_new_program("9.9.9");
    draft.draft = true;
    let mut prerelease = FakeRelease::with_new_program("9.9.9");
    prerelease.prerelease = true;
    let named = FakeRelease::with_new_program("v9.9.9");
    let beta = FakeRelease::with_new_program("9.9.9-beta");
    for (case, release) in [
        ("draft", draft),
        ("pre-release", prerelease),
        ("v9.9.9", named),
        ("beta", beta),
    ] {
        let server = MockServer::start().await;
        release.serve(&server).await;
        let (status, output) = installed.update(&server.uri(), None).await;
        assert_eq!(status, 0, "{case}: {output}");
        assert!(output.contains("is up to date"), "{case}: {output}");
        assert!(!downloaded_anything(&server).await, "{case}: downloaded");
        installed.assert_unchanged(case);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_download_changes_nothing() {
    if skip_without_build() {
        return;
    }
    let new_program = std::fs::read(NEW_PROGRAM).unwrap();
    let mut cases: Vec<(&str, FakeRelease, &str)> = Vec::new();

    let mut wrong_digest = FakeRelease::with_new_program("9.9.9");
    wrong_digest.digest = Some(Some(format!("sha256:{}", "cd".repeat(32))));
    cases.push(("wrong digest", wrong_digest, "GitHub's digest says"));

    let mut no_digest = FakeRelease::with_new_program("9.9.9");
    no_digest.digest = Some(None);
    cases.push(("no digest", no_digest, "GitHub gives no SHA-256 digest of"));

    let mut other_digest = FakeRelease::with_new_program("9.9.9");
    other_digest.digest = Some(Some(format!("sha512:{}", "cd".repeat(64))));
    cases.push(("another algorithm", other_digest, "cannot be checked"));

    let mut damaged_digest = FakeRelease::with_new_program("9.9.9");
    damaged_digest.digest = Some(Some("sha256:not-hexadecimal".to_owned()));
    cases.push(("unreadable digest", damaged_digest, "cannot be checked"));

    let mut wrong_size = FakeRelease::with_new_program("9.9.9");
    let real = wrong_size.file.as_ref().unwrap().1.len() as u64;
    wrong_size.listed_size = Some(real + 1);
    cases.push(("size not as listed", wrong_size, "instead of the"));

    let mut smaller_size = FakeRelease::with_new_program("9.9.9");
    smaller_size.listed_size = Some(real - 1);
    cases.push(("size smaller than listed", smaller_size, "bytes"));

    // The program in the file says it is 9.9.9, but the release is 9.9.8.
    cases.push((
        "wrong version",
        FakeRelease::new("9.9.8", &new_program),
        "the new program says",
    ));

    // A damaged file, with the digest of the damaged file.
    let mut half = FakeRelease::with_new_program("9.9.9").file.unwrap().1;
    half.truncate(half.len() / 2);
    let damaged_reason = if build().package == Package::DiskImage {
        // hdiutil cannot open it.
        "the disk image cannot be opened"
    } else {
        "the new program"
    };
    cases.push((
        "damaged file",
        FakeRelease::with_file("9.9.9", half),
        damaged_reason,
    ));

    if build().package == Package::DiskImage {
        // Not a disk image at all: hdiutil refuses it.
        cases.push((
            "not a disk image",
            FakeRelease::with_file("9.9.9", b"this is not a disk image".to_vec()),
            "the disk image cannot be opened",
        ));
        // A disk image without RustMusic.app.
        cases.push((
            "no bundle in the disk image",
            FakeRelease::with_file("9.9.9", empty_disk_image()),
            "the disk image does not hold RustMusic.app",
        ));
    }

    for (case, release, reason) in cases {
        let installed = Installed::new();
        let server = MockServer::start().await;
        release.serve(&server).await;
        let (status, output) = installed.update(&server.uri(), None).await;
        assert_eq!(status, 1, "{case}: {output}");
        assert!(
            output.contains("could not be installed"),
            "{case}: {output}"
        );
        assert!(output.contains(reason), "{case}: {output}");
        installed.assert_unchanged(case);
    }
}

/// A disk image that holds no application.
#[cfg(target_os = "macos")]
fn empty_disk_image() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let content = dir.path().join("content");
    std::fs::create_dir(&content).unwrap();
    std::fs::write(content.join("README.txt"), b"nothing here").unwrap();
    let image = dir.path().join("empty.dmg");
    let status = Command::new("/usr/bin/hdiutil")
        .args([
            "create",
            "-quiet",
            "-volname",
            "RustMusic",
            "-fs",
            "HFS+",
            "-format",
            "UDZO",
        ])
        .arg("-srcfolder")
        .arg(&content)
        .arg(&image)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::read(&image).unwrap()
}

#[cfg(not(target_os = "macos"))]
fn empty_disk_image() -> Vec<u8> {
    Vec::new()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_file_for_this_system_the_new_version_is_only_reported() {
    let installed = Installed::new();
    let mut release = FakeRelease::with_new_program("9.9.9");
    // Only the file for a system nobody uses (which `serve` lists anyway).
    release.file = None;
    let server = MockServer::start().await;
    release.serve(&server).await;
    let (status, output) = installed.update(&server.uri(), None).await;
    assert_eq!(status, 1, "{output}");
    assert!(output.contains("9.9.9 is available"), "{output}");
    assert!(!downloaded_anything(&server).await);
    installed.assert_unchanged("no file");
}

/// On Linux, a copy that was not started from an AppImage, or whose `APPIMAGE` says something
/// that cannot be trusted, only reports the new version.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_linux_copy_that_is_not_its_appimage_only_reports_the_new_version() {
    if !appimages() {
        return;
    }
    let installed = Installed::new();
    let appdir = installed.env[1].1.clone();
    let plain = installed.folder().join("plain");
    std::fs::write(&plain, std::fs::read(PLAYER).unwrap()).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let cases: Vec<(&str, Variables, &str)> = vec![
        ("no AppImage at all", Vec::new(), "APPIMAGE is not set"),
        (
            "a plain program",
            vec![
                ("APPIMAGE".to_owned(), plain.display().to_string()),
                ("APPDIR".to_owned(), appdir.clone()),
            ],
            "which is not an AppImage",
        ),
        (
            "a relative path",
            vec![
                ("APPIMAGE".to_owned(), "RustMusic.AppImage".to_owned()),
                ("APPDIR".to_owned(), appdir.clone()),
            ],
            "not an absolute path",
        ),
        (
            "a folder",
            vec![
                (
                    "APPIMAGE".to_owned(),
                    installed.folder().display().to_string(),
                ),
                ("APPDIR".to_owned(), appdir.clone()),
            ],
            "not a regular file",
        ),
        (
            "the program not inside APPDIR",
            vec![
                ("APPIMAGE".to_owned(), installed.item.display().to_string()),
                ("APPDIR".to_owned(), elsewhere.path().display().to_string()),
            ],
            "does not run from APPDIR",
        ),
    ];
    for (case, env, reason) in cases {
        let server = MockServer::start().await;
        FakeRelease::with_new_program("9.9.9").serve(&server).await;
        let (status, output) = run_update(&installed.run, &env, &server.uri(), None).await;
        assert_eq!(status, 1, "{case}: {output}");
        assert!(
            output.contains("9.9.9 is available. This copy of RustMusic does not update itself"),
            "{case}: {output}"
        );
        assert!(output.contains(reason), "{case}: {output}");
        assert!(!downloaded_anything(&server).await, "{case}: downloaded");
        std::fs::remove_file(&plain).ok();
        assert_eq!(file_sum(&installed.item), installed.sum, "{case}");
        std::fs::write(&plain, b"plain").unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn when_github_cannot_be_asked_nothing_changes() {
    let installed = Installed::new();

    let limited = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-limit", "60")
                .insert_header("x-ratelimit-remaining", "0")
                .set_body_string(r#"{"message": "API rate limit exceeded"}"#),
        )
        .mount(&limited)
        .await;
    let (status, output) = installed.update(&limited.uri(), None).await;
    assert_eq!(status, 2, "{output}");
    assert!(
        output.contains("Could not look for a new version"),
        "{output}"
    );
    assert!(output.contains("rate limit"), "{output}");
    installed.assert_unchanged("rate limit");

    let broken = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&broken)
        .await;
    let (status, output) = installed.update(&broken.uri(), None).await;
    assert_eq!(status, 2, "{output}");
    installed.assert_unchanged("server error");

    // Nobody listening.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (status, output) = installed
        .update(&format!("http://127.0.0.1:{port}"), None)
        .await;
    assert_eq!(status, 2, "{output}");
    installed.assert_unchanged("no server");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_that_cannot_be_written_is_reported_quietly() {
    use std::os::unix::fs::PermissionsExt as _;
    if skip_without_build() {
        return;
    }
    let installed = Installed::new();
    let folder = installed.folder().to_path_buf();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    // The superuser writes anyway: then there is nothing to test.
    let probe = folder.join("probe");
    if std::fs::write(&probe, b"x").is_ok() {
        std::fs::remove_file(&probe).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("running as the superuser: the folder is always writable");
        return;
    }
    let server = MockServer::start().await;
    FakeRelease::with_new_program("9.9.9").serve(&server).await;
    let (status, output) = installed.update(&server.uri(), None).await;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(status, 1, "{output}");
    assert!(
        output.contains("9.9.9 is available, but RustMusic cannot write to its folder."),
        "{output}"
    );
    assert!(!downloaded_anything(&server).await);
    installed.assert_unchanged("read-only folder");
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bundle_is_replaced_whole_from_the_disk_image_and_keeps_its_name() {
    if skip_without_build() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("My Player.app");
    let macos = bundle.join("Contents/MacOS");
    std::fs::create_dir_all(&macos).unwrap();
    std::fs::copy(PLAYER, macos.join("rustmusic")).unwrap();
    std::fs::write(bundle.join("Contents/Info.plist"), b"old plist").unwrap();
    std::fs::write(dir.path().join("rustmusic-server"), b"server").unwrap();
    let program = dunce::canonicalize(macos.join("rustmusic")).unwrap();
    let bundle = dunce::canonicalize(&bundle).unwrap();

    let server = MockServer::start().await;
    FakeRelease::with_new_program("9.9.9").serve(&server).await;
    let (status, output) = run_update(&program, &[], &server.uri(), None).await;
    assert_eq!(status, 0, "{output}");
    assert_eq!(version_of(&program), "rustmusic 9.9.9");
    assert_eq!(
        std::fs::read(bundle.join("Contents/Info.plist")).unwrap(),
        b"new plist"
    );
    assert_eq!(
        std::fs::read(bundle.join("Contents/_CodeSignature/CodeResources")).unwrap(),
        b"seal"
    );
    let old = old_path(&bundle);
    assert_eq!(
        std::fs::read(old.join("Contents/Info.plist")).unwrap(),
        b"old plist"
    );
    // Only the bundle came out of the disk image (not its link to /Applications), and the
    // image is no longer attached.
    assert_eq!(
        listing(dir.path()),
        [
            "My Player.app",
            "My Player.app.before-update",
            "rustmusic-server"
        ]
    );
    let attached = Command::new("/usr/bin/hdiutil")
        .arg("info")
        .output()
        .unwrap();
    let attached = String::from_utf8_lossy(&attached.stdout);
    assert!(
        !attached.contains(STAGING_NAME),
        "the disk image is still attached: {attached}"
    );
    clean_up_as_at_start(&bundle);
    assert!(!old.exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_already_replaced_by_an_update_does_not_update_its_leftover() {
    if skip_without_build() {
        return;
    }
    // What an update leaves while the old copy still runs: the old program renamed with the
    // leftover suffix, and the new one under the program's name.
    let dir = tempfile::tempdir().unwrap();
    let new = dir.path().join("rustmusic");
    std::fs::copy(NEW_PROGRAM, &new).unwrap();
    let leftover = dunce::canonicalize(dir.path())
        .unwrap()
        .join(format!("rustmusic{LEFTOVER_SUFFIX}"));
    std::fs::copy(PLAYER, &leftover).unwrap();
    let (new_sum, leftover_sum) = (file_sum(&new), file_sum(&leftover));

    let server = MockServer::start().await;
    FakeRelease::with_new_program("9.9.9").serve(&server).await;
    let (status, output) = run_update(&leftover, &[], &server.uri(), None).await;
    assert_eq!(status, 0, "{output}");
    assert!(
        output.contains("A newer RustMusic is already installed. Restart RustMusic to use it."),
        "{output}"
    );
    assert!(!downloaded_anything(&server).await);
    assert_eq!(file_sum(&new), new_sum);
    assert_eq!(file_sum(&leftover), leftover_sum);
    assert_eq!(
        listing(dir.path()),
        ["rustmusic", "rustmusic.before-update"]
    );

    // Nothing in its place any more: said plainly, and nothing changes.
    std::fs::remove_file(&new).unwrap();
    let (status, output) = run_update(&leftover, &[], &server.uri(), None).await;
    assert_eq!(status, 1, "{output}");
    assert!(output.contains("nothing is at"), "{output}");
    assert_eq!(file_sum(&leftover), leftover_sum);
    assert!(!new.exists());
}
