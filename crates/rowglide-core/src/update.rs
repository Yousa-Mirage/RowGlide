//! Update check against the project's published GitHub releases.
//!
//! Only the latest published release is looked up: GitHub's `releases/latest` endpoint
//! skips drafts and prereleases, so they never count as updates. The request carries a
//! generic user agent and no user data. Nothing is downloaded or installed; callers show
//! the release page and let the user decide. Requests are blocking and bounded by a
//! global timeout and a response size limit, so callers run them off the GUI thread.

use serde_json::Value;
use std::{cmp::Ordering, fmt, time::Duration};
use ureq::{
    Agent, Proxy,
    tls::{RootCerts, TlsConfig},
};

/// GitHub API address of the latest published RowGlide release.
pub const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/Yousa-Mirage/RowGlide/releases/latest";

/// Prefix every release page must have before it is offered to the browser.
const RELEASE_PAGE_PREFIX: &str = "https://github.com/Yousa-Mirage/RowGlide/releases/";

/// Longest wait for the whole request, from connecting to reading the body.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Largest release response read; GitHub's are a few kilobytes plus the notes.
const MAX_RESPONSE_BYTES: u64 = 1 << 20;

/// Longest release-notes excerpt kept for display, in characters.
const MAX_NOTES_CHARS: usize = 600;

/// Why the latest release could not be determined. Every variant is a reason the
/// user can act on or retry; none means an update is available or not.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// The release server could not be reached or the transfer failed (offline, DNS,
    /// TLS, proxy or a response larger than the limit).
    #[error("Cannot reach the release server")]
    Network(#[source] Box<ureq::Error>),
    /// No response arrived within the request timeout.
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
    /// The release response lacks a required text field.
    #[error("The release response has no {0}")]
    MissingField(&'static str),
    /// The release page is not on the project's GitHub release pages, so it is not
    /// opened.
    #[error("The release page is not a RowGlide release page: {0}")]
    UntrustedPage(String),
    /// A release tag or the running version is not a semantic version.
    #[error("Not a version number: {0}")]
    InvalidVersion(String),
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

/// Source of the latest published release. The application injects the GitHub feed;
/// tests use fixed releases so they never reach the network.
pub trait ReleaseFeed: Send + Sync {
    /// Look up the latest published release. Blocking; call off the GUI thread.
    ///
    /// # Errors
    ///
    /// Returns the `UpdateError` that kept the release from being determined.
    fn latest(&self) -> Result<Release, UpdateError>;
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
    Ok(Release {
        version: Version::parse(tag)?,
        name: name.to_owned(),
        page: page.to_owned(),
        notes: excerpt(notes),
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

/// Releases published on GitHub, read through its REST API over HTTPS.
///
/// Certificates are verified with the operating system's trust store, and a proxy
/// configured through the standard environment variables (`HTTPS_PROXY`, `ALL_PROXY`,
/// `NO_PROXY` and their lowercase forms) is used.
pub struct GitHubReleases {
    /// API address of the latest release.
    url: String,
    /// HTTP client with the timeout, TLS and status settings applied.
    agent: Agent,
}

impl Default for GitHubReleases {
    /// The feed for RowGlide's public releases.
    fn default() -> Self {
        Self::at(
            LATEST_RELEASE_URL.to_owned(),
            TIMEOUT,
            Proxy::try_from_env(),
        )
    }
}

impl GitHubReleases {
    /// A feed reading the release object at `url` through `proxy` (direct when
    /// `None`), giving up after `timeout`.
    fn at(url: String, timeout: Duration, proxy: Option<Proxy>) -> Self {
        let agent = Agent::config_builder()
            .timeout_global(Some(timeout))
            .proxy(proxy)
            .http_status_as_error(false)
            .user_agent(format!("RowGlide/{}", env!("CARGO_PKG_VERSION")))
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent();
        Self { url, agent }
    }
}

impl ReleaseFeed for GitHubReleases {
    /// Request the latest release and parse it. HTTP 404 means no release is
    /// published; 403 or 429 with the rate-limit headers means the limit is used up.
    fn latest(&self) -> Result<Release, UpdateError> {
        let mut response = self
            .agent
            .get(&self.url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .call()
            .map_err(transfer_error)?;
        let status = response.status().as_u16();
        let exhausted = response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|remaining| remaining.as_bytes() == b"0");
        match status {
            200 => {
                let text = response
                    .body_mut()
                    .with_config()
                    .limit(MAX_RESPONSE_BYTES)
                    .read_to_string()
                    .map_err(transfer_error)?;
                parse_release(&text)
            }
            404 => Err(UpdateError::NoRelease),
            429 => Err(UpdateError::RateLimited),
            403 if exhausted => Err(UpdateError::RateLimited),
            _ => Err(UpdateError::Status(status)),
        }
    }
}

/// Classify a client failure, keeping timeouts apart from other transfer errors.
fn transfer_error(error: ureq::Error) -> UpdateError {
    match error {
        ureq::Error::Timeout(_) => UpdateError::Timeout,
        error => UpdateError::Network(Box::new(error)),
    }
}

#[cfg(test)]
mod tests;
