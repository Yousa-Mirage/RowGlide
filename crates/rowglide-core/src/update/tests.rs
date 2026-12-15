use super::{
    Asset, GitHubReleases, MAX_NOTES_CHARS, Release, ReleaseFeed, StagedUpdate, Unsupported,
    UpdateError, UpdateStatus, Version, check_for_update,
    install::{Installation, cleanup},
    listed_digest, parse_release,
};
use crate::Cancellation;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    net::TcpListener,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};

/// Test result whose failures carry any error.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Whether a feed error is the one a test case expects.
type Expected = fn(&UpdateError) -> bool;

/// Server thread yielding the raw requests it received.
type Server = thread::JoinHandle<io::Result<Vec<String>>>;

/// A release object as GitHub returns it, for tag `tag` with the given notes.
fn release_json(tag: &str, body: &str) -> String {
    serde_json::json!({
        "tag_name": tag,
        "name": format!("Rowglide {tag}"),
        "html_url": format!("https://github.com/Yousa-Mirage/RowGlide/releases/tag/{tag}"),
        "draft": false,
        "prerelease": false,
        "body": body,
    })
    .to_string()
}

/// A feed that always reports `tag` as the latest release and installs nothing.
struct Fixed(&'static str);

impl ReleaseFeed for Fixed {
    /// Parse the fixed tag as a release; never touches the network.
    fn latest(&self) -> Result<Release, UpdateError> {
        parse_release(&release_json(self.0, ""))
    }

    /// Fixed releases have no files.
    fn installable(&self, _: &Release) -> Result<(), UpdateError> {
        Err(UpdateError::NoPackage)
    }

    /// Fixed releases have no files.
    fn stage(
        &self,
        _: &Release,
        _: &dyn Fn(u64, u64),
        _: &Cancellation,
    ) -> Result<Box<dyn StagedUpdate>, UpdateError> {
        Err(UpdateError::NoPackage)
    }
}

/// Serve `response` verbatim to the first connection on a local port and return the
/// URL to request with the thread that yields the raw request it received.
fn serve(response: Vec<u8>) -> io::Result<(String, Server)> {
    let (base, server) = serve_routes(vec![("/releases/latest", response)])?;
    Ok((format!("{base}/releases/latest"), server))
}

/// Serve each `(path, response)` once, in any order, on a local port; requests for
/// other paths get 404. Returns the base URL and the thread yielding the requests.
fn serve_routes(routes: Vec<(&'static str, Vec<u8>)>) -> io::Result<(String, Server)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = thread::spawn(move || {
        let mut routes = routes;
        let mut requests = Vec::new();
        while !routes.is_empty() {
            let (mut stream, _) = listener.accept()?;
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
            let answer = match routes.iter().position(|(route, _)| *route == path) {
                Some(index) => routes.remove(index).1,
                None => response("404 Not Found", "", ""),
            };
            // The client may give up first (limit tests), so write failures are ignored.
            let _ = stream.write_all(&answer);
            requests.push(request);
        }
        Ok(requests)
    });
    Ok((base, server))
}

/// Wait for a stub server and return the requests it received.
fn finish(server: Server) -> io::Result<Vec<String>> {
    server
        .join()
        .map_err(|_| io::Error::other("stub server panicked"))?
}

/// An HTTP/1.1 response with `status`, extra `headers` lines and `body`.
fn response(status: &str, headers: &str, body: &str) -> Vec<u8> {
    bytes_response(status, headers, body.as_bytes())
}

/// An HTTP/1.1 response with `status`, extra `headers` lines and a binary `body`.
fn bytes_response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut answer = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
        body.len()
    )
    .into_bytes();
    answer.extend_from_slice(body);
    answer
}

/// A direct (proxy-less) feed for `url` with a short timeout and no installation.
fn local_feed(url: String) -> GitHubReleases {
    GitHubReleases::local(
        url,
        Duration::from_millis(500),
        Err(Unsupported::UnknownLocation),
        "rowglide-test.exe",
    )
}

/// Lowercase hex SHA-256 digest of `bytes`.
fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Versions order as semantic versioning specifies, ignoring a `v` prefix and build
/// metadata, and print without them.
#[test]
fn versions_follow_semantic_precedence() -> TestResult {
    let ordered = [
        "0.9.9",
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
        "1.0.1",
        "1.2.0",
        "2.0.0",
    ]
    .map(Version::parse)
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    assert!(ordered.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(
        Version::parse("v0.2.0")?,
        Version::parse(" 0.2.0+build.7 ")?
    );
    assert_eq!(Version::parse("V1.0.0-rc.1+x")?.to_string(), "1.0.0-rc.1");
    assert!(Version::parse("1.0.0-rc.1")?.is_prerelease());
    assert!(!Version::parse("1.0.0")?.is_prerelease());
    Ok(())
}

/// Anything but three plain numbers and well-formed prerelease identifiers is rejected.
#[test]
fn malformed_versions_are_rejected() {
    for text in [
        "",
        "latest",
        "1.2",
        "1.2.3.4",
        "01.2.3",
        "1.02.3",
        "1.2.x",
        "1.2.3-",
        "1.2.3-a..b",
        "1.2.3-01",
        "1.2.3-ü",
        "-1.2.3",
    ] {
        assert!(
            matches!(Version::parse(text), Err(UpdateError::InvalidVersion(_))),
            "{text:?} parsed"
        );
    }
}

/// Release objects yield the version, title, trusted page and a bounded notes excerpt;
/// incomplete, untrusted or malformed responses fail with their own reasons.
#[test]
fn release_responses_are_parsed_and_checked() -> TestResult {
    let release = parse_release(&release_json("v0.3.0", "\n- Faster\n"))?;
    assert_eq!(release.version, Version::parse("0.3.0")?);
    assert_eq!(release.name, "Rowglide v0.3.0");
    assert_eq!(
        release.page,
        "https://github.com/Yousa-Mirage/RowGlide/releases/tag/v0.3.0"
    );
    assert_eq!(release.notes, "- Faster");

    let long = "新".repeat(MAX_NOTES_CHARS + 5);
    let notes = parse_release(&release_json("v0.3.0", &long))?.notes;
    assert_eq!(notes.chars().count(), MAX_NOTES_CHARS + 1);
    assert!(notes.ends_with('…'));

    let untitled = serde_json::json!({
        "tag_name": "v0.3.0",
        "name": " ",
        "html_url": "https://github.com/Yousa-Mirage/RowGlide/releases/tag/v0.3.0",
    });
    let untitled = parse_release(&untitled.to_string())?;
    assert_eq!(untitled.name, "v0.3.0");
    assert_eq!(untitled.notes, "");

    let missing = serde_json::json!({ "html_url": "https://github.com/x" }).to_string();
    assert!(matches!(
        parse_release(&missing),
        Err(UpdateError::MissingField("tag_name"))
    ));
    for page in [
        "https://example.com/Yousa-Mirage/RowGlide/releases/tag/v0.3.0",
        "http://github.com/Yousa-Mirage/RowGlide/releases/tag/v0.3.0",
        "https://github.com/Yousa-Mirage/RowGlide-fork/releases/tag/v0.3.0",
    ] {
        let untrusted = serde_json::json!({ "tag_name": "v0.3.0", "html_url": page }).to_string();
        assert!(matches!(
            parse_release(&untrusted),
            Err(UpdateError::UntrustedPage(_))
        ));
    }
    assert!(matches!(
        parse_release(&release_json("nightly", "")),
        Err(UpdateError::InvalidVersion(_))
    ));
    assert!(matches!(parse_release("<html>"), Err(UpdateError::Json(_))));
    Ok(())
}

/// Only a newer release is an update; equal and older releases (development builds)
/// are up to date, and a prerelease build is older than its release.
#[test]
fn updates_are_releases_newer_than_the_running_version() -> TestResult {
    assert!(matches!(
        check_for_update(&Fixed("v0.3.0"), "0.2.0")?,
        UpdateStatus::Available(release) if release.version == Version::parse("0.3.0")?
    ));
    assert!(matches!(
        check_for_update(&Fixed("v0.3.0"), "0.3.0-beta.1")?,
        UpdateStatus::Available(_)
    ));
    for current in ["0.3.0", "0.4.0-dev"] {
        assert_eq!(
            check_for_update(&Fixed("v0.3.0"), current)?,
            UpdateStatus::UpToDate {
                latest: Version::parse("0.3.0")?
            }
        );
    }
    assert!(matches!(
        check_for_update(&Fixed("v0.3.0"), "dev"),
        Err(UpdateError::InvalidVersion(_))
    ));
    Ok(())
}

/// The HTTP feed asks GitHub's API for JSON with a generic user agent and parses a
/// successful answer.
#[test]
fn http_feed_reads_the_latest_release() -> TestResult {
    let (url, server) = serve(response(
        "200 OK",
        "Content-Type: application/json\r\n",
        &release_json("v9.0.0", "notes"),
    ))?;
    let release = local_feed(url).latest()?;
    assert_eq!(release.version, Version::parse("9.0.0")?);
    let request = finish(server)?.concat().to_ascii_lowercase();
    assert!(request.starts_with("get /releases/latest http/1.1\r\n"));
    assert!(request.contains("accept: application/vnd.github+json\r\n"));
    assert!(request.contains(&format!(
        "user-agent: rowglide/{}\r\n",
        env!("CARGO_PKG_VERSION")
    )));
    Ok(())
}

/// Missing releases, rate limits and other statuses are told apart.
#[test]
fn http_statuses_are_classified() -> TestResult {
    let cases: [(&str, &str, Expected); 5] = [
        ("404 Not Found", "", |error| {
            matches!(error, UpdateError::NoRelease)
        }),
        ("403 Forbidden", "X-RateLimit-Remaining: 0\r\n", |error| {
            matches!(error, UpdateError::RateLimited)
        }),
        ("429 Too Many Requests", "", |error| {
            matches!(error, UpdateError::RateLimited)
        }),
        ("403 Forbidden", "X-RateLimit-Remaining: 12\r\n", |error| {
            matches!(error, UpdateError::Status(403))
        }),
        ("502 Bad Gateway", "", |error| {
            matches!(error, UpdateError::Status(502))
        }),
    ];
    for (status, headers, expected) in cases {
        let (url, server) = serve(response(status, headers, "{}"))?;
        let result = local_feed(url).latest();
        assert!(
            result.as_ref().err().is_some_and(expected),
            "{status}: {result:?}"
        );
        finish(server)?;
    }
    Ok(())
}

/// Oversized bodies are refused, silent servers time out and refused connections fail
/// as transfer errors.
#[test]
fn transfer_failures_are_reported() -> TestResult {
    let huge = "x".repeat((1 << 20) + 1);
    let (url, server) = serve(response("200 OK", "", &huge))?;
    let result = local_feed(url).latest();
    assert!(
        matches!(result, Err(UpdateError::TooLarge(_))),
        "{result:?}"
    );
    finish(server)?;

    let silent = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/", silent.local_addr()?);
    let result = local_feed(url).latest();
    assert!(matches!(result, Err(UpdateError::Timeout)), "{result:?}");
    drop(silent);

    let closed = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/", closed.local_addr()?);
    drop(closed);
    let result = local_feed(url).latest();
    assert!(matches!(result, Err(UpdateError::Network(_))), "{result:?}");
    Ok(())
}

/// Assets keep their name, size, address and `sha256:` digest; assets with
/// addresses outside the project's downloads or without a size are skipped.
#[test]
fn release_assets_are_parsed() -> TestResult {
    let digest = "AB".repeat(32);
    let release = serde_json::json!({
        "tag_name": "v1.0.0",
        "html_url": "https://github.com/Yousa-Mirage/RowGlide/releases/tag/v1.0.0",
        "assets": [
            {
                "name": "rowglide-x86_64-pc-windows-msvc.exe",
                "size": 10,
                "digest": format!("sha256:{digest}"),
                "browser_download_url": "https://github.com/Yousa-Mirage/RowGlide/releases/download/v1.0.0/rowglide-x86_64-pc-windows-msvc.exe",
            },
            {
                "name": "SHA256SUMS.txt",
                "size": 5,
                "digest": "md5:0",
                "browser_download_url": "https://github.com/Yousa-Mirage/RowGlide/releases/download/v1.0.0/SHA256SUMS.txt",
            },
            {
                "name": "evil.exe",
                "size": 1,
                "browser_download_url": "https://example.com/evil.exe",
            },
            {
                "name": "sizeless.exe",
                "browser_download_url": "https://github.com/Yousa-Mirage/RowGlide/releases/download/v1.0.0/sizeless.exe",
            },
        ],
    });
    let release = parse_release(&release.to_string())?;
    let names = release
        .assets
        .iter()
        .map(|asset| asset.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        ["rowglide-x86_64-pc-windows-msvc.exe", "SHA256SUMS.txt"]
    );
    let windows = release
        .asset("rowglide-x86_64-pc-windows-msvc.exe")
        .ok_or("missing asset")?;
    assert_eq!(windows.size, 10);
    assert_eq!(
        windows.sha256.as_deref(),
        Some(digest.to_ascii_lowercase().as_str())
    );
    assert_eq!(
        release.asset("SHA256SUMS.txt").ok_or("missing")?.sha256,
        None
    );
    Ok(())
}

/// Checksum lists match whole file names in text or binary (`*`) mode and ignore
/// malformed digests.
#[test]
fn checksum_lists_are_read() {
    let digest = "0f".repeat(32);
    let list =
        format!("{digest}  rowglide-a.tar.gz\n{digest} *rowglide-b.exe\nnot-hex  rowglide-c.dmg\n");
    assert_eq!(
        listed_digest(&list, "rowglide-a.tar.gz"),
        Some(digest.clone())
    );
    assert_eq!(listed_digest(&list, "rowglide-b.exe"), Some(digest));
    assert_eq!(listed_digest(&list, "rowglide-c.dmg"), None);
    assert_eq!(listed_digest(&list, "rowglide-a.tar"), None);
}

/// A release at `base` with one file `name` holding `contents`, optionally with its
/// digest.
fn release_with(
    base: &str,
    name: &str,
    contents: &[u8],
    digest: Option<String>,
) -> Result<Release, UpdateError> {
    Ok(Release {
        version: Version::parse("9.0.0")?,
        name: "RowGlide v9.0.0".into(),
        page: "https://github.com/Yousa-Mirage/RowGlide/releases/tag/v9.0.0".into(),
        notes: String::new(),
        assets: vec![Asset {
            name: name.to_owned(),
            url: format!("{base}/download/{name}"),
            size: contents.len() as u64,
            sha256: digest,
        }],
    })
}

/// A feed installing `package` files over `installation`, talking to `base`.
fn installing_feed(base: &str, installation: Installation, package: &str) -> GitHubReleases {
    GitHubReleases::local(
        format!("{base}/releases/latest"),
        Duration::from_secs(5),
        Ok(installation),
        package,
    )
}

/// Sorted entry names of `directory`.
fn names(directory: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

/// An executable release file is downloaded with progress, verified, staged under a
/// lock next to the program and swapped in under the program's own name (here one the
/// user renamed), not the release file's; the old program is kept until cleanup.
#[test]
fn executables_are_staged_and_swapped_in() -> TestResult {
    let directory = tempfile::tempdir()?;
    let program = directory.path().join("RowGlide.exe");
    fs::write(&program, b"old program")?;
    let new = b"new program".repeat(1000);
    let (base, server) = serve_routes(vec![(
        "/download/rowglide-x86_64-pc-windows-msvc.exe",
        bytes_response("200 OK", "", &new),
    )])?;
    let release = release_with(
        &base,
        "rowglide-x86_64-pc-windows-msvc.exe",
        &new,
        Some(sha256(&new)),
    )?;
    let feed = installing_feed(
        &base,
        Installation::Executable(program.clone()),
        "rowglide-x86_64-pc-windows-msvc.exe",
    );
    feed.installable(&release)?;
    assert_eq!(names(directory.path())?, ["RowGlide.exe"]);

    let received = AtomicU64::new(0);
    let staged = feed.stage(
        &release,
        &|bytes, total| {
            assert_eq!(total, new.len() as u64);
            received.store(bytes, Ordering::Relaxed)
        },
        &Cancellation::default(),
    )?;
    finish(server)?;
    assert_eq!(received.load(Ordering::Relaxed), new.len() as u64);
    assert_eq!(staged.version(), &Version::parse("9.0.0")?);
    let staging = names(directory.path())?;
    assert_eq!(staging.len(), 3, "{staging:?}");
    assert!(
        staging
            .iter()
            .any(|name| name.starts_with(".rowglide-update-") && name.ends_with(".lock"))
    );
    assert!(
        staging
            .iter()
            .any(|name| name.starts_with(".rowglide-update-") && name.ends_with(".new"))
    );

    // Cleanup leaves another holder's staging area alone.
    cleanup(directory.path());
    assert_eq!(names(directory.path())?.len(), 3);

    staged.install(false)?;
    assert_eq!(fs::read(&program)?, new);
    let after = names(directory.path())?;
    assert_eq!(after.len(), 2, "{after:?}");
    let old = after
        .iter()
        .find(|name| name.starts_with(".rowglide-old-") && name.ends_with(".exe"))
        .ok_or("old program missing")?;
    assert_eq!(fs::read(directory.path().join(old))?, b"old program");
    cleanup(directory.path());
    assert_eq!(names(directory.path())?, ["RowGlide.exe"]);
    Ok(())
}

/// The program is taken from the release archive and made executable.
#[test]
fn archives_install_their_program() -> TestResult {
    let new = b"#!/bin/sh\necho new\n".to_vec();
    let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    for (path, contents) in [
        ("rowglide-test/README.md", b"readme".as_slice()),
        ("rowglide-test/rowglide", new.as_slice()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive.append_data(&mut header, path, contents)?;
    }
    let archive = archive.into_inner()?.finish()?;

    let directory = tempfile::tempdir()?;
    let program = directory.path().join("rowglide");
    fs::write(&program, b"old")?;
    let (base, server) = serve_routes(vec![(
        "/download/rowglide-test.tar.gz",
        bytes_response("200 OK", "", &archive),
    )])?;
    let release = release_with(
        &base,
        "rowglide-test.tar.gz",
        &archive,
        Some(sha256(&archive)),
    )?;
    let feed = installing_feed(
        &base,
        Installation::Executable(program.clone()),
        "rowglide-test.tar.gz",
    );
    feed.stage(&release, &|_, _| {}, &Cancellation::default())?
        .install(false)?;
    finish(server)?;
    assert_eq!(fs::read(&program)?, new);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&program)?.permissions().mode() & 0o777, 0o755);
    }
    Ok(())
}

/// Without a GitHub digest, the release's checksum list supplies it.
#[test]
fn checksum_lists_back_up_missing_digests() -> TestResult {
    let new = b"new program".to_vec();
    let list = format!("{}  rowglide-test.exe\n", sha256(&new));
    let (base, server) = serve_routes(vec![
        (
            "/download/rowglide-test.exe",
            bytes_response("200 OK", "", &new),
        ),
        ("/download/SHA256SUMS.txt", response("200 OK", "", &list)),
    ])?;
    let mut release = release_with(&base, "rowglide-test.exe", &new, None)?;
    release.assets.push(Asset {
        name: "SHA256SUMS.txt".into(),
        url: format!("{base}/download/SHA256SUMS.txt"),
        size: list.len() as u64,
        sha256: None,
    });
    let directory = tempfile::tempdir()?;
    let program = directory.path().join("rowglide.exe");
    fs::write(&program, b"old")?;
    let feed = installing_feed(
        &base,
        Installation::Executable(program.clone()),
        "rowglide-test.exe",
    );
    feed.stage(&release, &|_, _| {}, &Cancellation::default())?
        .install(false)?;
    finish(server)?;
    assert_eq!(fs::read(&program)?, new);
    Ok(())
}

/// Corrupt, short and cancelled downloads fail with their reason and leave nothing
/// but the installed program behind.
#[test]
fn failed_downloads_leave_no_files() -> TestResult {
    let new = b"new program".to_vec();
    let cancelled = Cancellation::default();
    cancelled.cancel();
    let cases: [(Vec<u8>, Option<String>, &Cancellation, Expected); 3] = [
        (
            new.clone(),
            Some(sha256(b"other")),
            &Cancellation::default(),
            |error| matches!(error, UpdateError::ChecksumMismatch),
        ),
        (
            new[..4].to_vec(),
            Some(sha256(&new)),
            &Cancellation::default(),
            |error| {
                matches!(
                    error,
                    UpdateError::SizeMismatch {
                        expected: 11,
                        actual: 4
                    }
                )
            },
        ),
        (new.clone(), Some(sha256(&new)), &cancelled, |error| {
            matches!(error, UpdateError::Cancelled)
        }),
    ];
    for (served, digest, cancel, expected) in cases {
        let directory = tempfile::tempdir()?;
        let program = directory.path().join("rowglide.exe");
        fs::write(&program, b"old")?;
        let (base, server) = serve_routes(vec![(
            "/download/rowglide-test.exe",
            bytes_response("200 OK", "", &served),
        )])?;
        let release = release_with(&base, "rowglide-test.exe", &new, digest)?;
        let feed = installing_feed(
            &base,
            Installation::Executable(program),
            "rowglide-test.exe",
        );
        let result = feed.stage(&release, &|_, _| {}, cancel).map(|_| ());
        assert!(result.as_ref().err().is_some_and(expected), "{result:?}");
        finish(server)?;
        assert_eq!(names(directory.path())?, ["rowglide.exe"]);
    }
    Ok(())
}

/// Releases that cannot be installed here say why before anything is downloaded.
#[test]
fn uninstallable_releases_explain_why() -> TestResult {
    let directory = tempfile::tempdir()?;
    let program = directory.path().join("rowglide.exe");
    fs::write(&program, b"old")?;
    let base = "http://127.0.0.1:9";
    let release = release_with(base, "rowglide-test.exe", b"x", None)?;

    let other = installing_feed(
        base,
        Installation::Executable(program.clone()),
        "rowglide-other.exe",
    );
    assert!(matches!(
        other.installable(&release),
        Err(UpdateError::NoPackage)
    ));
    let bundle = installing_feed(
        base,
        Installation::Bundle(directory.path().join("R.app")),
        "rowglide-test.exe",
    );
    assert!(matches!(
        bundle.installable(&release),
        Err(UpdateError::Unsupported(Unsupported::PackageMismatch))
    ));
    let translocated = GitHubReleases::local(
        base.into(),
        Duration::from_secs(1),
        Err(Unsupported::Translocated),
        "rowglide-test.exe",
    );
    assert!(matches!(
        translocated.installable(&release),
        Err(UpdateError::Unsupported(Unsupported::Translocated))
    ));
    let feed = installing_feed(base, Installation::Executable(program), "rowglide-test.exe");
    assert!(matches!(
        feed.stage(&release, &|_, _| {}, &Cancellation::default()),
        Err(UpdateError::ChecksumUnavailable)
    ));
    assert_eq!(names(directory.path())?, ["rowglide.exe"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = directory.path().join("locked");
        fs::create_dir(&locked)?;
        fs::write(locked.join("rowglide"), b"old")?;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555))?;
        let feed = installing_feed(
            base,
            Installation::Executable(locked.join("rowglide")),
            "rowglide-test.exe",
        );
        let result = feed.installable(&release);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;
        assert!(
            matches!(result, Err(UpdateError::NotWritable { .. })),
            "{result:?}"
        );
    }
    Ok(())
}

/// On macOS the bundle is copied out of the disk image and replaces the installed
/// bundle as a whole.
#[cfg(target_os = "macos")]
#[test]
fn disk_images_replace_the_bundle() -> TestResult {
    let work = tempfile::tempdir()?;
    let source = work.path().join("source");
    let executable = source.join("RowGlide.app/Contents/MacOS");
    fs::create_dir_all(&executable)?;
    fs::write(executable.join("rowglide"), b"new program")?;
    let image = work.path().join("update.dmg");
    let created = std::process::Command::new("hdiutil")
        .args([
            "create",
            "-quiet",
            "-fs",
            "HFS+",
            "-format",
            "UDZO",
            "-ov",
            "-volname",
            "RowGlide",
            "-srcfolder",
        ])
        .arg(&source)
        .arg(&image)
        .status()?;
    assert!(created.success());
    let contents = fs::read(&image)?;

    let installed = work.path().join("Applications");
    let bundle = installed.join("RowGlide.app");
    fs::create_dir_all(bundle.join("Contents/MacOS"))?;
    fs::write(bundle.join("Contents/MacOS/rowglide"), b"old program")?;
    let (base, server) = serve_routes(vec![(
        "/download/rowglide-test.dmg",
        bytes_response("200 OK", "", &contents),
    )])?;
    let release = release_with(
        &base,
        "rowglide-test.dmg",
        &contents,
        Some(sha256(&contents)),
    )?;
    let feed = installing_feed(
        &base,
        Installation::Bundle(bundle.clone()),
        "rowglide-test.dmg",
    );
    feed.stage(&release, &|_, _| {}, &Cancellation::default())?
        .install(false)?;
    finish(server)?;
    assert_eq!(
        fs::read(bundle.join("Contents/MacOS/rowglide"))?,
        b"new program"
    );
    cleanup(&installed);
    assert_eq!(names(&installed)?, ["RowGlide.app"]);
    Ok(())
}
