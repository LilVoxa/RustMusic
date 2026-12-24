//! Talking to GitHub: the latest release of the repository, the file made for this build with
//! GitHub's SHA-256 digest of it, and a download that stops at its listed size.
//!
//! Only public endpoints are used, without an account or a key: GitHub sees the computer's
//! IP address and the User-Agent (the program's name and version).

use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
use reqwest::{Response, StatusCode, redirect};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{Build, Version};

/// The repository of RustMusic on GitHub, by its number rather than its owner and name.
///
/// GitHub keeps a repository's number through renames and transfers, so the player still
/// finds its releases if the repository or its owner is renamed; and a different repository
/// that later takes the old owner and name can never be mistaken for this one.
pub const REPOSITORY_ID: u64 = 1_484_461_827;
/// GitHub's API.
pub const DEFAULT_API: &str = "https://api.github.com";
/// The page of the latest release, opened in the browser when the player cannot install it.
pub const RELEASES_PAGE: &str = "https://github.com/LilVoxa/RustMusic/releases/latest";
/// The version of GitHub's REST API the answers are read in.
pub const API_VERSION: &str = "2022-11-28";
/// Largest release description accepted.
pub const MAX_RELEASE_BYTES: u64 = 1024 * 1024;
/// Largest release file accepted (every extension is built in, so the files are large).
pub const MAX_PACKAGE_BYTES: u64 = 512 * 1024 * 1024;
/// Time allowed to open a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for the next piece of an answer.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Time allowed for the release description.
const SMALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Time allowed for the whole release file: some 300 MB, also over a slow connection. One that
/// stops answering is given up long before, after [`READ_TIMEOUT`].
const PACKAGE_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// Most redirects followed (the download of an asset is one redirect to GitHub's file host).
const MAX_REDIRECTS: usize = 5;

/// A release, as GitHub describes it (only the fields used).
#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub draft: bool,
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// A file attached to a release.
#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub id: u64,
    pub name: String,
    pub size: u64,
    /// `sha256:<hex>`, when GitHub gives it.
    #[serde(default)]
    pub digest: Option<String>,
}

/// The version of `release` when it is a published release (not a draft or a pre-release)
/// whose tag is a plain `N.N.N` newer than `current`.
pub fn newer_version(release: &Release, current: Version) -> Option<Version> {
    if release.draft || release.prerelease {
        return None;
    }
    Version::parse(&release.tag_name).filter(|version| *version > current)
}

/// The file made for `build`, named exactly `RustMusic-<tag>-<system>.<extension>`.
pub fn choose_asset<'a>(release: &'a Release, build: &Build) -> Option<&'a Asset> {
    let name = build.asset_name(&release.tag_name);
    release.assets.iter().find(|asset| asset.name == name)
}

/// The SHA-256 in GitHub's `digest` field of an asset (`sha256:<64 hexadecimal digits>`).
/// There is no other list of sums, so a file without a digest, with a digest made with another
/// algorithm, or with one that cannot be read, cannot be checked: an error, and no update.
pub fn digest_sha256(asset: &Asset) -> Result<[u8; 32], String> {
    let Some(digest) = asset.digest.as_deref() else {
        return Err(format!(
            "GitHub gives no SHA-256 digest of {}, so it cannot be checked",
            asset.name
        ));
    };
    digest
        .strip_prefix("sha256:")
        .and_then(parse_sha256)
        .ok_or_else(|| {
            format!(
                "GitHub's digest of {} is not a SHA-256 that can be read ({digest:?}), so it \
                 cannot be checked",
                asset.name
            )
        })
}

/// 64 hexadecimal digits.
fn parse_sha256(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut sum = [0u8; 32];
    for (index, byte) in sum.iter_mut().enumerate() {
        let pair = hex.get(index * 2..index * 2 + 2)?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(sum)
}

/// Lower-case hexadecimal.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Why a request to GitHub did not give what was asked.
#[derive(Debug)]
pub enum FetchError {
    /// No answer: no connection, a timeout, a refused or broken connection.
    Network(String),
    /// An answer whose status is not a success.
    Status {
        status: StatusCode,
        url: String,
        rate_limited: bool,
    },
    /// An answer that is too large, of the wrong size, or cannot be read.
    Invalid(String),
    /// The download could not be written.
    Disk(io::Error),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(message) | Self::Invalid(message) => f.write_str(message),
            Self::Status {
                status,
                url,
                rate_limited,
            } => {
                write!(f, "{url} answered {status}")?;
                if *rate_limited {
                    f.write_str(" (rate limit reached)")?;
                }
                Ok(())
            }
            Self::Disk(error) => write!(f, "the download cannot be written: {error}"),
        }
    }
}

/// An error of reqwest with its causes, which say what really went wrong.
fn describe(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn network(error: &reqwest::Error) -> FetchError {
    FetchError::Network(describe(error))
}

/// The client for GitHub's API.
pub struct GitHub {
    client: reqwest::Client,
    api: String,
    token: Option<String>,
}

impl GitHub {
    /// A client for the API at `api` (normally [`DEFAULT_API`]). Plain `http://` is refused
    /// unless `allow_http`; certificates are checked as usual. `token` is sent as a bearer
    /// token (only the test builds set one).
    pub fn new(api: &str, allow_http: bool, token: Option<String>) -> Result<Self, String> {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static(API_VERSION),
        );
        let client = reqwest::Client::builder()
            .user_agent(rustmusic_core::online::USER_AGENT)
            .default_headers(headers)
            .https_only(!allow_http)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .redirect(redirect::Policy::limited(MAX_REDIRECTS))
            .build()
            .map_err(|error| format!("cannot create the HTTP client: {}", describe(&error)))?;
        Ok(Self {
            client,
            api: api.trim_end_matches('/').to_owned(),
            token,
        })
    }

    fn release_url(&self) -> String {
        format!("{}/repositories/{REPOSITORY_ID}/releases/latest", self.api)
    }

    fn asset_url(&self, asset: &Asset) -> String {
        format!(
            "{}/repositories/{REPOSITORY_ID}/releases/assets/{}",
            self.api, asset.id
        )
    }

    async fn get(
        &self,
        url: &str,
        accept: &str,
        timeout: Duration,
    ) -> Result<Response, FetchError> {
        let mut request = self.client.get(url).header(ACCEPT, accept).timeout(timeout);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|error| network(&error))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let rate_limited = status == StatusCode::TOO_MANY_REQUESTS
            || response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|remaining| remaining.as_bytes() == b"0");
        Err(FetchError::Status {
            status,
            url: url.to_owned(),
            rate_limited,
        })
    }

    /// The latest published release, or `None` when the repository has none.
    pub async fn latest_release(&self) -> Result<Option<Release>, FetchError> {
        let url = self.release_url();
        let response = match self
            .get(&url, "application/vnd.github+json", SMALL_TIMEOUT)
            .await
        {
            Ok(response) => response,
            Err(FetchError::Status { status, .. }) if status == StatusCode::NOT_FOUND => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let body = read_limited(response, MAX_RELEASE_BYTES).await?;
        serde_json::from_slice(&body).map(Some).map_err(|error| {
            FetchError::Invalid(format!("{url} gave an unreadable answer: {error}"))
        })
    }

    /// Downloads a release file into the new file `path`, at most [`MAX_PACKAGE_BYTES`] and
    /// exactly its listed size, and returns its SHA-256.
    pub async fn download_package(
        &self,
        asset: &Asset,
        path: &Path,
    ) -> Result<[u8; 32], FetchError> {
        if asset.size > MAX_PACKAGE_BYTES {
            return Err(FetchError::Invalid(format!(
                "{} is listed with {} bytes, more than the {MAX_PACKAGE_BYTES} accepted",
                asset.name, asset.size
            )));
        }
        let mut response = self
            .get(
                &self.asset_url(asset),
                "application/octet-stream",
                PACKAGE_TIMEOUT,
            )
            .await?;
        if let Some(length) = response.content_length()
            && length != asset.size
        {
            return Err(FetchError::Invalid(format!(
                "{} has {length} bytes instead of the {} listed",
                asset.name, asset.size
            )));
        }
        let mut file = File::create_new(path).map_err(FetchError::Disk)?;
        let mut hasher = Sha256::new();
        let mut received: u64 = 0;
        while let Some(chunk) = response.chunk().await.map_err(|error| network(&error))? {
            received = received.saturating_add(chunk.len() as u64);
            if received > asset.size {
                return Err(FetchError::Invalid(format!(
                    "{} is larger than the {} bytes listed",
                    asset.name, asset.size
                )));
            }
            hasher.update(&chunk);
            file.write_all(&chunk).map_err(FetchError::Disk)?;
        }
        if received != asset.size {
            return Err(FetchError::Invalid(format!(
                "{} has {received} bytes instead of the {} listed",
                asset.name, asset.size
            )));
        }
        file.sync_all().map_err(FetchError::Disk)?;
        let mut sum = [0u8; 32];
        sum.copy_from_slice(hasher.finalize().as_slice());
        Ok(sum)
    }
}

/// Reads a whole answer, giving up as soon as it is larger than `limit`.
async fn read_limited(mut response: Response, limit: u64) -> Result<Vec<u8>, FetchError> {
    let too_large = || FetchError::Invalid(format!("an answer was larger than {limit} bytes"));
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| network(&error))? {
        if (body.len() as u64).saturating_add(chunk.len() as u64) > limit {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(id: u64, name: &str) -> Asset {
        Asset {
            id,
            name: name.to_owned(),
            size: 10,
            digest: None,
        }
    }

    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.to_owned(),
            draft: false,
            prerelease: false,
            assets: [
                "RustMusic-{tag}-windows-x64.exe",
                "RustMusic-{tag}-linux-x64.AppImage",
                "RustMusic-{tag}-linux-arm64.AppImage",
                "RustMusic-{tag}-macos-arm64.dmg",
                "RustMusic-{tag}-macos-x64.dmg",
                "RustMusic-{tag}-linux-x64.tar.gz",
                "rustmusic-{tag}-x86_64-pc-windows-msvc.zip",
                "SHA256SUMS.txt",
            ]
            .iter()
            .enumerate()
            .map(|(id, name)| asset(id as u64 + 1, &name.replace("{tag}", tag)))
            .collect(),
        }
    }

    #[test]
    fn a_release_counts_when_published_plain_and_newer() {
        let current = Version::new(5, 3, 0);
        assert_eq!(
            newer_version(&release("5.4.0"), current),
            Some(Version::new(5, 4, 0))
        );
        assert_eq!(
            newer_version(&release("5.10.0"), Version::new(5, 9, 0)),
            Some(Version::new(5, 10, 0))
        );
        assert_eq!(newer_version(&release("5.3.0"), current), None, "same");
        assert_eq!(newer_version(&release("5.2.0"), current), None, "older");
        for tag in ["v5.4.0", "5.4", "5.4.0-beta", "latest", ""] {
            assert_eq!(newer_version(&release(tag), current), None, "{tag}");
        }
        let mut draft = release("6.0.0");
        draft.draft = true;
        assert_eq!(newer_version(&draft, current), None);
        let mut prerelease = release("6.0.0");
        prerelease.prerelease = true;
        assert_eq!(newer_version(&prerelease, current), None);
    }

    #[test]
    fn each_build_takes_exactly_its_own_file() {
        let release = release("5.5.0");
        let name = |build: &Build| choose_asset(&release, build).map(|asset| asset.name.clone());
        for (build, expected) in [
            (Build::WINDOWS_X64, "RustMusic-5.5.0-windows-x64.exe"),
            (Build::LINUX_X64, "RustMusic-5.5.0-linux-x64.AppImage"),
            (Build::LINUX_ARM64, "RustMusic-5.5.0-linux-arm64.AppImage"),
            (Build::MACOS_ARM64, "RustMusic-5.5.0-macos-arm64.dmg"),
            (Build::MACOS_X64, "RustMusic-5.5.0-macos-x64.dmg"),
        ] {
            assert_eq!(name(&build).as_deref(), Some(expected));
        }

        // Without the exact name, nothing is chosen.
        let mut renamed = release.clone();
        for asset in &mut renamed.assets {
            asset.name = asset.name.replace("RustMusic-", "rustmusic-");
        }
        assert!(choose_asset(&renamed, &Build::LINUX_X64).is_none());
        let empty = Release {
            assets: Vec::new(),
            ..release
        };
        assert!(choose_asset(&empty, &Build::WINDOWS_X64).is_none());
    }

    #[test]
    fn this_build_is_one_of_the_five_or_none() {
        let this = crate::update::this_build();
        let expected = if cfg!(all(
            target_os = "linux",
            target_arch = "x86_64",
            target_env = "gnu"
        )) {
            Some(Build::LINUX_X64)
        } else if cfg!(all(
            target_os = "linux",
            target_arch = "aarch64",
            target_env = "gnu"
        )) {
            Some(Build::LINUX_ARM64)
        } else if cfg!(all(windows, target_arch = "x86_64", target_env = "msvc")) {
            Some(Build::WINDOWS_X64)
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Some(Build::MACOS_ARM64)
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            Some(Build::MACOS_X64)
        } else {
            None
        };
        assert_eq!(this, expected);
    }

    #[test]
    fn only_a_readable_sha256_digest_lets_a_file_be_checked() {
        let hex = "69b82f3e4e4eb0e8517a7ddb68eaad593254301530ea24682abd739fb3275993";
        let mut file = asset(1, "RustMusic-5.5.0-linux-x64.AppImage");
        file.digest = Some(format!("sha256:{hex}"));
        assert_eq!(to_hex(&digest_sha256(&file).unwrap()), hex);
        file.digest = Some(format!("sha256:{}", hex.to_uppercase()));
        assert_eq!(to_hex(&digest_sha256(&file).unwrap()), hex);

        // No digest, another algorithm, or a damaged one: refused, naming the file.
        for digest in [
            None,
            Some("sha512:abcd".to_owned()),
            Some("sha256:abcd".to_owned()),
            Some(format!("sha256:{}g", &hex[..63])),
            Some(format!("sha256:{hex}0")),
            Some(hex.to_owned()),
            Some(String::new()),
        ] {
            file.digest = digest.clone();
            let error = digest_sha256(&file).unwrap_err();
            assert!(
                error.contains("RustMusic-5.5.0-linux-x64.AppImage"),
                "{digest:?}: {error}"
            );
            assert!(error.contains("cannot be checked"), "{digest:?}: {error}");
        }
    }

    #[test]
    fn the_release_description_of_github_is_understood() {
        let json = r#"{
            "url": "https://api.github.com/repos/LilVoxa/RustMusic/releases/1",
            "tag_name": "5.5.0", "name": "5.5.0", "draft": false, "prerelease": false,
            "assets": [{
                "id": 123, "name": "RustMusic-5.5.0-windows-x64.exe", "size": 333,
                "digest": "sha256:69b82f3e4e4eb0e8517a7ddb68eaad593254301530ea24682abd739fb3275993",
                "browser_download_url": "https://github.com/x"
            }, {"id": 124, "name": "a.dmg", "size": 5, "digest": null}]
        }"#;
        let release: Release = serde_json::from_str(json).unwrap();
        assert_eq!(release.tag_name, "5.5.0");
        assert_eq!(release.assets.len(), 2);
        assert_eq!(release.assets[0].id, 123);
        assert!(digest_sha256(&release.assets[0]).is_ok());
        assert!(release.assets[1].digest.is_none());
        // Without the draft or pre-release flags, the answer is not trusted.
        assert!(serde_json::from_str::<Release>(r#"{"tag_name": "9.9.9"}"#).is_err());
    }

    #[test]
    fn a_rate_limit_is_named_in_the_report() {
        let error = FetchError::Status {
            status: StatusCode::FORBIDDEN,
            url: "https://api.github.com/x".to_owned(),
            rate_limited: true,
        };
        assert_eq!(
            error.to_string(),
            "https://api.github.com/x answered 403 Forbidden (rate limit reached)"
        );
    }
}
