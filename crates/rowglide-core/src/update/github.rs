//! RowGlide's GitHub releases, read and downloaded over HTTPS with reqwest's blocking
//! client.

use super::{
    Asset, CHECKSUMS_NAME, LATEST_RELEASE_URL, Release, ReleaseFeed, StagedUpdate, Unsupported,
    UpdateError,
    install::{self, Installation, Session},
    listed_digest, parse_release,
};
use crate::Cancellation;
use reqwest::{
    blocking::{Client, Response},
    header::ACCEPT,
};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    time::Duration,
};

/// Longest wait to connect and for the release lookup's answer.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Longest wait to connect, for an answer and for each chunk of a download; a
/// download as a whole may take as long as it keeps receiving data.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Largest release response read; GitHub's are a few kilobytes plus the notes.
const MAX_RESPONSE_BYTES: u64 = 1 << 20;

/// Largest checksum list read.
const MAX_CHECKSUMS_BYTES: u64 = 64 << 10;

/// Largest release file downloaded; RowGlide's are well below 100 MiB.
const MAX_PACKAGE_BYTES: u64 = 1 << 30;

/// Size of each read while downloading and hashing.
const CHUNK_BYTES: usize = 256 << 10;

/// Releases published on GitHub, read through its REST API over HTTPS.
///
/// Certificates are verified with the operating system's trust store, and the
/// system's or environment's (`HTTPS_PROXY`, `NO_PROXY`) proxy settings are used.
/// Each operation builds its own client, so nothing stays open between checks.
pub struct GitHubReleases {
    /// API address of the latest release.
    url: String,
    /// Time limit for connecting and for the release lookup.
    lookup_timeout: Duration,
    /// Time limit for connecting and for each read of a download.
    download_timeout: Duration,
    /// Whether system and environment proxies apply; tests talk to local servers
    /// directly.
    proxy: bool,
    /// The running installation, or why it cannot replace itself.
    installation: Result<Installation, Unsupported>,
    /// Name of this platform's release file, such as
    /// `rowglide-x86_64-pc-windows-msvc.exe`.
    package: String,
}

impl Default for GitHubReleases {
    /// The feed for RowGlide's public releases, installing over the running program.
    fn default() -> Self {
        Self {
            url: LATEST_RELEASE_URL.to_owned(),
            lookup_timeout: LOOKUP_TIMEOUT,
            download_timeout: DOWNLOAD_TIMEOUT,
            proxy: true,
            installation: Installation::current(),
            package: install::package_name(env!("ROWGLIDE_TARGET")),
        }
    }
}

impl GitHubReleases {
    /// A direct (proxy-less) feed reading the release object at `url` with
    /// `timeout` for every wait, installing `package` files over `installation`.
    #[cfg(test)]
    pub(super) fn local(
        url: String,
        timeout: Duration,
        installation: Result<Installation, Unsupported>,
        package: &str,
    ) -> Self {
        Self {
            url,
            lookup_timeout: timeout,
            download_timeout: timeout,
            proxy: false,
            installation,
            package: package.to_owned(),
        }
    }

    /// A blocking client with the generic user agent and `timeout` for connecting,
    /// for the answer and for each body read.
    ///
    /// # Errors
    ///
    /// Returns `Network` when the TLS or proxy configuration cannot be loaded.
    fn client(&self, timeout: Duration) -> Result<Client, UpdateError> {
        let builder = Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout)
            .user_agent(format!("RowGlide/{}", env!("CARGO_PKG_VERSION")));
        let builder = if self.proxy {
            builder
        } else {
            builder.no_proxy()
        };
        builder.build().map_err(UpdateError::Network)
    }

    /// The installation and this platform's file in `release`, if both exist.
    fn target<'a>(
        &'a self,
        release: &'a Release,
    ) -> Result<(&'a Installation, &'a Asset), UpdateError> {
        let installation = self
            .installation
            .as_ref()
            .map_err(|reason| UpdateError::Unsupported(*reason))?;
        let asset = release.asset(&self.package).ok_or(UpdateError::NoPackage)?;
        Ok((installation, asset))
    }

    /// The published SHA-256 digest of `asset`: GitHub's own digest, otherwise its
    /// line in the release's checksum list.
    ///
    /// # Errors
    ///
    /// Returns `ChecksumUnavailable` when neither exists, or the transfer error.
    fn digest(&self, release: &Release, asset: &Asset) -> Result<String, UpdateError> {
        if let Some(digest) = &asset.sha256 {
            return Ok(digest.clone());
        }
        let list = release
            .asset(CHECKSUMS_NAME)
            .ok_or(UpdateError::ChecksumUnavailable)?;
        let client = self.client(self.lookup_timeout)?;
        let text = read_text(get(&client, &list.url)?, MAX_CHECKSUMS_BYTES)?;
        listed_digest(&text, &asset.name).ok_or(UpdateError::ChecksumUnavailable)
    }

    /// Download `asset` into `file`, checking that exactly its published size arrives
    /// and that the SHA-256 digest equals `expected`.
    ///
    /// # Errors
    ///
    /// Returns `Cancelled`, transfer errors, `SizeMismatch`, `ChecksumMismatch` or
    /// `Io` for local write failures. The caller removes the partial file.
    fn download(
        &self,
        asset: &Asset,
        expected: &str,
        file: &mut impl Write,
        progress: &dyn Fn(u64, u64),
        cancel: &Cancellation,
    ) -> Result<(), UpdateError> {
        let client = self.client(self.download_timeout)?;
        let mut response = get(&client, &asset.url)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; CHUNK_BYTES];
        let mut received = 0_u64;
        loop {
            cancel.check().map_err(|_| UpdateError::Cancelled)?;
            let read = match response.read(&mut buffer) {
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(read_error(error)),
            };
            if read == 0 {
                break;
            }
            received += read as u64;
            if received > asset.size {
                return Err(UpdateError::SizeMismatch {
                    expected: asset.size,
                    actual: received,
                });
            }
            let chunk = &buffer[..read];
            hasher.update(chunk);
            file.write_all(chunk)?;
            progress(received, asset.size);
        }
        if received != asset.size {
            return Err(UpdateError::SizeMismatch {
                expected: asset.size,
                actual: received,
            });
        }
        file.flush()?;
        if format!("{:x}", hasher.finalize()) != expected {
            return Err(UpdateError::ChecksumMismatch);
        }
        Ok(())
    }
}

impl ReleaseFeed for GitHubReleases {
    /// Request the latest release and parse it. HTTP 404 means no release is
    /// published; 403 or 429 with the rate-limit headers means the limit is used up.
    fn latest(&self) -> Result<Release, UpdateError> {
        let client = self.client(self.lookup_timeout)?;
        let response = client
            .get(&self.url)
            .header(ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .map_err(transfer_error)?;
        match response.status().as_u16() {
            200 => parse_release(&read_text(response, MAX_RESPONSE_BYTES)?),
            404 => Err(UpdateError::NoRelease),
            _ => Err(status_error(&response)),
        }
    }

    /// Check the release file, the installation and the folder's writability by
    /// creating and removing a staging lock next to the program.
    fn installable(&self, release: &Release) -> Result<(), UpdateError> {
        let (installation, asset) = self.target(release)?;
        Session::create(installation, &asset.name).map(drop)
    }

    /// Claim a staging area next to the program, download and verify this platform's
    /// file there and unpack the new program from it.
    fn stage(
        &self,
        release: &Release,
        progress: &dyn Fn(u64, u64),
        cancel: &Cancellation,
    ) -> Result<Box<dyn StagedUpdate>, UpdateError> {
        let (installation, asset) = self.target(release)?;
        if asset.size > MAX_PACKAGE_BYTES {
            return Err(UpdateError::TooLarge(MAX_PACKAGE_BYTES));
        }
        let session = Session::create(installation, &asset.name)?;
        let expected = self.digest(release, asset)?;
        let mut file = session.create_download()?;
        self.download(asset, &expected, &mut file, progress, cancel)?;
        file.sync_all()?;
        drop(file);
        cancel.check().map_err(|_| UpdateError::Cancelled)?;
        session.finish(release.version.clone(), cancel)
    }
}

/// GET `url` and require HTTP 200.
///
/// # Errors
///
/// Returns transfer errors, `RateLimited` or `Status` for other answers.
fn get(client: &Client, url: &str) -> Result<Response, UpdateError> {
    let response = client.get(url).send().map_err(transfer_error)?;
    if response.status().as_u16() == 200 {
        Ok(response)
    } else {
        Err(status_error(&response))
    }
}

/// `RateLimited` for 429, or 403 with no requests left; `Status` otherwise.
fn status_error(response: &Response) -> UpdateError {
    let status = response.status().as_u16();
    let exhausted = response
        .headers()
        .get("x-ratelimit-remaining")
        .is_some_and(|remaining| remaining.as_bytes() == b"0");
    match status {
        429 => UpdateError::RateLimited,
        403 if exhausted => UpdateError::RateLimited,
        _ => UpdateError::Status(status),
    }
}

/// Read a text body of at most `limit` bytes, replacing invalid UTF-8.
///
/// # Errors
///
/// Returns `TooLarge` beyond the limit, or the transfer error.
fn read_text(response: Response, limit: u64) -> Result<String, UpdateError> {
    let mut bytes = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > limit {
        return Err(UpdateError::TooLarge(limit));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Classify a client failure, keeping timeouts apart from other transfer errors.
fn transfer_error(error: reqwest::Error) -> UpdateError {
    if error.is_timeout() {
        UpdateError::Timeout
    } else {
        UpdateError::Network(error)
    }
}

/// Classify a failure reading a response body: timeouts, the client's own transfer
/// errors, or other I/O failures.
fn read_error(error: io::Error) -> UpdateError {
    if error.kind() == io::ErrorKind::TimedOut {
        return UpdateError::Timeout;
    }
    if !error
        .get_ref()
        .is_some_and(|inner| inner.is::<reqwest::Error>())
    {
        return UpdateError::Io(error);
    }
    match error
        .into_inner()
        .map(|inner| inner.downcast::<reqwest::Error>())
    {
        Some(Ok(inner)) => transfer_error(*inner),
        Some(Err(other)) => UpdateError::Io(io::Error::other(other)),
        None => UpdateError::Io(io::Error::other("the download failed")),
    }
}
