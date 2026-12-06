use super::{
    GitHubReleases, MAX_NOTES_CHARS, MAX_RESPONSE_BYTES, Release, ReleaseFeed, UpdateError,
    UpdateStatus, Version, check_for_update, parse_release,
};
use std::{
    io::{self, Read, Write},
    net::TcpListener,
    thread,
    time::Duration,
};

/// Test result whose failures carry any error.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Whether a feed error is the one a test case expects.
type Expected = fn(&UpdateError) -> bool;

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

/// A feed that always reports `tag` as the latest release.
struct Fixed(&'static str);

impl ReleaseFeed for Fixed {
    /// Parse the fixed tag as a release; never touches the network.
    fn latest(&self) -> Result<Release, UpdateError> {
        parse_release(&release_json(self.0, ""))
    }
}

/// Serve `response` verbatim to the first connection on a local port and return the
/// URL to request with the thread that yields the raw request it received.
fn serve(response: Vec<u8>) -> io::Result<(String, thread::JoinHandle<io::Result<String>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/releases/latest", listener.local_addr()?);
    let server = thread::spawn(move || {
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
        // The client may give up first (limit tests), so write failures are ignored.
        let _ = stream.write_all(&response);
        Ok(String::from_utf8_lossy(&request).into_owned())
    });
    Ok((url, server))
}

/// An HTTP/1.1 response with `status`, extra `headers` lines and `body`.
fn response(status: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// A direct (proxy-less) feed for `url` with a short timeout.
fn local_feed(url: String) -> GitHubReleases {
    GitHubReleases::at(url, Duration::from_millis(500), None)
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
    let request = server
        .join()
        .map_err(|_| io::Error::other("stub server panicked"))??
        .to_ascii_lowercase();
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
        server
            .join()
            .map_err(|_| io::Error::other("stub server panicked"))??;
    }
    Ok(())
}

/// Oversized bodies, silent servers and refused connections fail as transfer errors,
/// with timeouts reported separately.
#[test]
fn transfer_failures_are_reported() -> TestResult {
    let huge = "x".repeat(usize::try_from(MAX_RESPONSE_BYTES)? + 1);
    let (url, server) = serve(response("200 OK", "", &huge))?;
    let result = local_feed(url).latest();
    assert!(matches!(result, Err(UpdateError::Network(_))), "{result:?}");
    server
        .join()
        .map_err(|_| io::Error::other("stub server panicked"))??;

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
