//! Files the operating system asks the running application to open.
//!
//! macOS delivers documents opened from Finder (double-click, "Open With", dropping on
//! the Dock icon) as `file://` URLs through an Apple Event rather than as process
//! arguments, both when that launches the app and while it is already running. The
//! platform callback runs outside any GPUI context, possibly before the window exists,
//! so it only queues paths; the workspace drains the queue once it is created.

use async_channel::{Receiver, Sender};
use std::path::PathBuf;

/// Create the queue between the platform's open-URL callback and the workspace.
///
/// The queue is unbounded because each entry is one user gesture's paths; requests
/// that arrive before the window opens wait in it until the workspace reads them.
pub(crate) fn queue() -> (Sender<Vec<PathBuf>>, Receiver<Vec<PathBuf>>) {
    async_channel::unbounded()
}

/// Turn URLs from the platform into local paths, in order.
///
/// Only `file` URLs with a local path are kept, with percent-encoding decoded. Other
/// schemes and malformed URLs are ignored, since RowGlide registers no URL schemes.
pub(crate) fn file_paths(urls: &[String]) -> Vec<PathBuf> {
    urls.iter()
        .filter_map(|text| url::Url::parse(text).ok())
        .filter(|url| url.scheme() == "file")
        .filter_map(|url| url.to_file_path().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::file_paths;
    use std::path::PathBuf;

    /// File URLs decode to paths in order; other schemes and malformed text are
    /// skipped. Unix-only because the expected paths are Unix paths.
    #[cfg(unix)]
    #[test]
    fn file_urls_become_paths() {
        let urls = [
            "file:///Users/me/Data/a%20b.parquet",
            "https://example.com/c.parquet",
            "file:///Users/me/%E6%95%B0%E6%8D%AE/sales/",
            "not a url",
        ]
        .map(String::from);
        assert_eq!(
            file_paths(&urls),
            [
                PathBuf::from("/Users/me/Data/a b.parquet"),
                PathBuf::from("/Users/me/数据/sales"),
            ]
        );
    }
}
