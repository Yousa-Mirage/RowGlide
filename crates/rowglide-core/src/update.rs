//! Update check and self-update from the project's published GitHub releases.
//!
//! Only the latest published release is looked up: GitHub's `releases/latest` endpoint
//! skips drafts and prereleases, so they never count as updates. Requests carry a
//! generic user agent and no user data, and are blocking, so callers run them off the
//! GUI thread.
//!
//! Installing downloads this platform's release file, checks its size and SHA-256
//! digest against the values GitHub publishes for the release (no signature is
//! involved, so this detects damaged or incomplete downloads, not a replaced release),
//! stages the new program next to the installed one and swaps it in by renaming; see
//! `install`. The old program is removed at the next start by
//! `cleanup_update_leftovers`.

mod github;
mod install;

pub use github::GitHubReleases;
pub use install::cleanup_update_leftovers;

use serde_json::Value;
use std::{cmp::Ordering, fmt, io, path::PathBuf};

/// GitHub API address of the latest published RowGlide release.
pub const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/Yousa-Mirage/RowGlide/releases/latest";

/// Prefix every release page must have before it is offered to the browser.
const RELEASE_PAGE_PREFIX: &str = "https://github.com/Yousa-Mirage/RowGlide/releases/";

/// Prefix every release file address must have before it is downloaded.
const DOWNLOAD_PREFIX: &str = "https://github.com/Yousa-Mirage/RowGlide/releases/download/";

/// Name of the release file listing `SHA-256  name` lines for the other files.
const CHECKSUMS_NAME: &str = "SHA256SUMS.txt";

/// Longest release-notes excerpt kept for display, in characters.
const MAX_NOTES_CHARS: usize = 600;

/// Why an installation cannot replace itself, so the release page is offered instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// The running program's location could not be determined.
    UnknownLocation,
    /// On macOS, the program is not inside an `.app` bundle (such as a development
    /// build), so there is no bundle to replace.
    NotBundled,
    /// macOS runs the app from a temporary read-only copy (App Translocation), usually
    /// because it was opened from the download location; moving it to Applications
    /// first fixes this.
    Translocated,
    /// The release file for this platform does not match how the program is installed.
    PackageMismatch,
}

/// Why the latest release could not be determined or installed. Every variant is a
/// reason the user can act on or retry; none means an update is available or not.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// The release server could not be reached or the transfer failed (offline, DNS,
    /// TLS or proxy).
    #[error("Cannot reach the release server")]
    Network(#[source] reqwest::Error),
    /// No response or data arrived within the time limit.
    #[error("The release server did not respond in time")]
    Timeout,
    /// GitHub's API rate limit for this network address is used up.
    #[error("The release server's rate limit is reached")]
    RateLimited,
    /// The project has no published release yet.
    #[error("No release is published")]
    NoRelease,
    /// The server answered with an unexpected HTTP status.
    #[error("The release server answered with HTTP status {0}")]
    Status(u16),
    /// The response body was not JSON.
    #[error("The release response is not valid JSON")]
    Json(#[from] serde_json::Error),
    /// The release response lacks a required field.
    #[error("The release response has no {0}")]
    MissingField(&'static str),
    /// The release page is not on the project's GitHub release pages, so it is not
    /// opened.
    #[error("The release page is not a RowGlide release page: {0}")]
    UntrustedPage(String),
    /// A release tag or the running version is not a semantic version.
    #[error("Not a version number: {0}")]
    InvalidVersion(String),
    /// A response or file is larger than its limit, in bytes.
    #[error("The download is larger than {0} bytes")]
    TooLarge(u64),
    /// The release has no file for this platform.
    #[error("The release has no file for this platform")]
    NoPackage,
    /// This installation cannot replace itself.
    #[error("This installation cannot be updated automatically: {0:?}")]
    Unsupported(Unsupported),
    /// The folder holding the program cannot be written, such as a system folder
    /// without administrator rights.
    #[error("Cannot write to {path}")]
    NotWritable {
        /// Folder that would receive the new program.
        path: PathBuf,
        /// Underlying failure creating a file there.
        #[source]
        source: io::Error,
    },
    /// GitHub publishes no SHA-256 digest for the release file.
    #[error("The release file has no published checksum")]
    ChecksumUnavailable,
    /// The downloaded file's SHA-256 digest differs from the published one.
    #[error("The downloaded file does not match its published checksum")]
    ChecksumMismatch,
    /// The downloaded file's length differs from the published size.
    #[error("Downloaded {actual} bytes instead of {expected}")]
    SizeMismatch {
        /// Size published for the release file.
        expected: u64,
        /// Bytes actually received.
        actual: u64,
    },
    /// The release file does not contain the program where it is expected.
    #[error("The release file does not contain RowGlide")]
    PackageContents,
    /// A system tool used for installing (`hdiutil`, `ditto` or `open` on macOS)
    /// failed or could not be started.
    #[error("{program} failed: {detail}")]
    Tool {
        /// Name of the tool.
        program: &'static str,
        /// The tool's error output or exit status.
        detail: String,
    },
    /// Reading or writing local files failed while staging or installing.
    #[error("File operation failed")]
    Io(#[from] io::Error),
    /// The user cancelled the download.
    #[error("The download was cancelled")]
    Cancelled,
}

/// One dot-separated prerelease identifier, ordered as semantic versioning specifies:
/// numeric identifiers compare numerically and sort before alphanumeric ones.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Identifier {
    /// Digits only, such as `2` in `1.0.0-beta.2`.
    Numeric(u64),
    /// Any other identifier, such as `beta`, compared as ASCII text.
    Text(String),
}

impl fmt::Display for Identifier {
    /// Write the identifier as it appears in a version.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Numeric(value) => write!(formatter, "{value}"),
            Self::Text(value) => formatter.write_str(value),
        }
    }
}

/// A semantic version such as `0.2.0` or `1.0.0-beta.1`, with an optional leading `v`.
///
/// Build metadata after `+` is accepted and ignored, so two versions differing only in
/// it are equal. A version with a prerelease part sorts before the same release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    /// Major version.
    major: u64,
    /// Minor version.
    minor: u64,
    /// Patch version.
    patch: u64,
    /// Prerelease identifiers; empty for a release.
    pre: Vec<Identifier>,
}

impl Version {
    /// Parse `text` such as `v0.2.0` or `1.0.0-rc.1+build.5`, ignoring surrounding
    /// whitespace.
    ///
    /// # Errors
    ///
    /// Returns `UpdateError::InvalidVersion` unless the text has exactly three numeric
    /// parts without leading zeros and well-formed prerelease identifiers.
    pub fn parse(text: &str) -> Result<Self, UpdateError> {
        let invalid = || UpdateError::InvalidVersion(text.to_owned());
        let trimmed = text.trim();
        let trimmed = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
        let core = trimmed.split_once('+').map_or(trimmed, |(core, _)| core);
        let (release, pre) = match core.split_once('-') {
            Some((release, pre)) => (release, Some(pre)),
            None => (core, None),
        };
        let numbers = release
            .split('.')
            .map(number)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(invalid)?;
        let [major, minor, patch] = numbers[..] else {
            return Err(invalid());
        };
        let pre = match pre {
            None => Vec::new(),
            Some(pre) => pre
                .split('.')
                .map(identifier)
                .collect::<Option<Vec<_>>>()
                .ok_or_else(invalid)?,
        };
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// Whether this is a prerelease such as `1.0.0-beta.1`.
    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

/// A version number part: ASCII digits without a leading zero, or `None`.
fn number(part: &str) -> Option<u64> {
    let digits = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    (digits && (part == "0" || !part.starts_with('0')))
        .then(|| part.parse().ok())
        .flatten()
}

/// A prerelease identifier: a number without leading zeros, or non-empty ASCII
/// letters, digits and hyphens; `None` otherwise.
fn identifier(part: &str) -> Option<Identifier> {
    if let Some(value) = number(part) {
        return Some(Identifier::Numeric(value));
    }
    let valid = !part.is_empty()
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && !part.bytes().all(|byte| byte.is_ascii_digit());
    valid.then(|| Identifier::Text(part.to_owned()))
}

impl Ord for Version {
    /// Semantic-version precedence: numeric parts first, then a release after its
    /// prereleases, then prerelease identifiers left to right, fewer identifiers first
    /// when all shared ones are equal.
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for Version {
    /// Total order from `Ord`.
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    /// Write the version without a `v` prefix or build metadata, such as `1.0.0-rc.1`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)?;
        for (index, identifier) in self.pre.iter().enumerate() {
            formatter.write_str(if index == 0 { "-" } else { "." })?;
            write!(formatter, "{identifier}")?;
        }
        Ok(())
    }
}

/// One downloadable file of a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    /// File name, such as `rowglide-x86_64-pc-windows-msvc.exe`.
    pub name: String,
    /// Download address, always under the project's release downloads.
    pub url: String,
    /// Published size in bytes.
    pub size: u64,
    /// Published SHA-256 digest as lowercase hex, when GitHub reports one.
    pub sha256: Option<String>,
}

/// The latest published release as reported by the release feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Version parsed from the release tag.
    pub version: Version,
    /// Release title, or the tag when the release has no title.
    pub name: String,
    /// Release page on GitHub, always under the project's release pages.
    pub page: String,
    /// Start of the release notes, trimmed to a short excerpt ending in `…` when cut;
    /// empty when the release has none.
    pub notes: String,
    /// Downloadable files with trusted addresses; others are left out.
    pub assets: Vec<Asset>,
}

impl Release {
    /// The file named `name`, if the release has it.
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

/// Outcome of comparing the latest release with the running version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    /// The latest release is newer than the running version.
    Available(Release),
    /// The running version is the latest release or newer (a development build).
    UpToDate {
        /// The latest published version.
        latest: Version,
    },
}

/// A downloaded and verified new program, staged next to the installed one.
///
/// Dropping it without `install` removes the staged files.
pub trait StagedUpdate: Send {
    /// Version of the staged program.
    fn version(&self) -> &Version;

    /// Replace the installed program with the staged one, then start the new program
    /// when `relaunch` is set. The caller should quit right after a relaunch.
    ///
    /// The running program keeps working from its moved-away copy until it exits;
    /// that copy is removed at the next start. If the swap fails, the original
    /// program is put back.
    ///
    /// # Errors
    ///
    /// Returns `Io` when the swap fails and `Tool` or `Io` when the new program cannot
    /// be started; a failed start leaves the new program installed.
    fn install(self: Box<Self>, relaunch: bool) -> Result<(), UpdateError>;
}

/// Source of the latest published release and installer for it. The application
/// injects the GitHub feed; tests use fixed releases so they never reach the network.
pub trait ReleaseFeed: Send + Sync {
    /// Look up the latest published release. Blocking; call off the GUI thread.
    ///
    /// # Errors
    ///
    /// Returns the `UpdateError` that kept the release from being determined.
    fn latest(&self) -> Result<Release, UpdateError>;

    /// Whether `release` can be installed here: it has this platform's file, the
    /// installation can replace itself and its folder is writable. Briefly creates a
    /// file next to the program; no network access.
    ///
    /// # Errors
    ///
    /// Returns `NoPackage`, `Unsupported` or `NotWritable` with the reason.
    fn installable(&self, release: &Release) -> Result<(), UpdateError>;

    /// Download this platform's file of `release`, verify it and stage the new
    /// program. Blocking; reports bytes received and the file's total size through
    /// `progress` and stops with
    /// `Cancelled` soon after `cancel` is triggered. Partial files are removed on
    /// every failure.
    ///
    /// # Errors
    ///
    /// Returns the reason staging failed, including those of `installable`.
    fn stage(
        &self,
        release: &Release,
        progress: &dyn Fn(u64, u64),
        cancel: &crate::Cancellation,
    ) -> Result<Box<dyn StagedUpdate>, UpdateError>;
}

/// Look up the latest release in `feed` and compare it with `current`, the running
/// version such as `env!("CARGO_PKG_VERSION")`. Blocking like `ReleaseFeed::latest`.
///
/// # Errors
///
/// Returns `UpdateError::InvalidVersion` when `current` is not a version, otherwise
/// the feed's error.
pub fn check_for_update(
    feed: &dyn ReleaseFeed,
    current: &str,
) -> Result<UpdateStatus, UpdateError> {
    let current = Version::parse(current)?;
    let release = feed.latest()?;
    Ok(if release.version > current {
        UpdateStatus::Available(release)
    } else {
        UpdateStatus::UpToDate {
            latest: release.version,
        }
    })
}

/// Parse a GitHub release object, requiring `tag_name` and a trusted `html_url`.
/// Assets need a name, a size and a download address under the project's releases;
/// others are skipped. A `digest` of the form `sha256:<hex>` becomes the asset's
/// checksum.
///
/// # Errors
///
/// Returns `Json` for malformed JSON, `MissingField` for absent text fields,
/// `UntrustedPage` for pages outside the project's releases and `InvalidVersion` for
/// tags that are not versions.
fn parse_release(text: &str) -> Result<Release, UpdateError> {
    let value: Value = serde_json::from_str(text)?;
    let field = |name: &'static str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .ok_or(UpdateError::MissingField(name))
    };
    let tag = field("tag_name")?;
    let page = field("html_url")?;
    if !page.starts_with(RELEASE_PAGE_PREFIX) {
        return Err(UpdateError::UntrustedPage(page.to_owned()));
    }
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(tag);
    let notes = value.get("body").and_then(Value::as_str).unwrap_or("");
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .map(|assets| assets.iter().filter_map(parse_asset).collect())
        .unwrap_or_default();
    Ok(Release {
        version: Version::parse(tag)?,
        name: name.to_owned(),
        page: page.to_owned(),
        notes: excerpt(notes),
        assets,
    })
}

/// One release file from a GitHub asset object, or `None` when it lacks a name or
/// size or its address is outside the project's release downloads.
fn parse_asset(value: &Value) -> Option<Asset> {
    let name = value.get("name")?.as_str()?;
    let url = value.get("browser_download_url")?.as_str()?;
    let size = value.get("size")?.as_u64()?;
    if !url.starts_with(DOWNLOAD_PREFIX) {
        return None;
    }
    let sha256 = value
        .get("digest")
        .and_then(Value::as_str)
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .and_then(hex_digest);
    Some(Asset {
        name: name.to_owned(),
        url: url.to_owned(),
        size,
        sha256,
    })
}

/// `text` as a lowercase SHA-256 hex digest, or `None` unless it is 64 hex digits.
fn hex_digest(text: &str) -> Option<String> {
    (text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| text.to_ascii_lowercase())
}

/// The digest listed for `name` in a `sha256sum`-style file (`<hex>  <name>` or
/// `<hex> *<name>` per line), or `None` when it is not listed.
fn listed_digest(checksums: &str, name: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let (digest, file) = line.trim().split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        (file == name).then(|| hex_digest(digest)).flatten()
    })
}

/// The trimmed start of `notes`, cut to `MAX_NOTES_CHARS` characters with `…` added
/// when anything was left out.
fn excerpt(notes: &str) -> String {
    let notes = notes.trim();
    match notes.char_indices().nth(MAX_NOTES_CHARS) {
        Some((end, _)) => format!("{}…", notes[..end].trim_end()),
        None => notes.to_owned(),
    }
}

#[cfg(test)]
mod tests;
