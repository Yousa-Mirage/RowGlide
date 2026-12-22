//! Default programs on macOS, changed through `NSWorkspace`.

use block2::RcBlock;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSBundle, NSError, NSString};
use objc2_uniform_type_identifiers::UTType;
use rowglide_core::DefaultAppError;
use std::sync::mpsc;

/// Formats by display name, with the extensions whose content types are changed.
const FORMATS: [(&str, &[&str]); 3] = [
    ("Parquet", &["parquet", "pq"]),
    ("CSV", &["csv"]),
    ("JSON Lines", &["jsonl", "ndjson"]),
];

/// Make the running bundle the default application of every content type macOS assigns
/// to the extensions, waiting for each change (macOS may ask the user to confirm).
///
/// # Errors
///
/// Returns `NotBundled` outside an application bundle, or `Refused` naming the formats
/// macOS did not change; the remaining formats are still changed.
pub(super) fn make_default() -> Result<(), DefaultAppError> {
    let bundle = NSBundle::mainBundle();
    if bundle.bundleIdentifier().is_none() {
        return Err(DefaultAppError::NotBundled);
    }
    let application = bundle.bundleURL();
    let workspace = NSWorkspace::sharedWorkspace();
    let mut refused = Vec::new();
    for (format, extensions) in FORMATS {
        // Extensions usually share one type, which must not be asked about twice.
        let mut types = Vec::new();
        for extension in extensions {
            match UTType::typeWithFilenameExtension(&NSString::from_str(extension)) {
                Some(content) if !types.contains(&content) => types.push(content),
                Some(_) => {}
                None => refused.push(format),
            }
        }
        for content in types {
            let (sender, finished) = mpsc::channel();
            let handler = RcBlock::new(move |error: *mut NSError| {
                // Fails only if the waiting side is gone, when nobody needs the answer.
                let _ = sender.send(error.is_null());
            });
            workspace.setDefaultApplicationAtURL_toOpenContentType_completionHandler(
                &application,
                &content,
                Some(&handler),
            );
            // Keep no sender here, so a handler macOS drops uncalled ends the wait.
            drop(handler);
            if !finished.recv().unwrap_or(false) {
                refused.push(format);
            }
        }
    }
    refused.dedup();
    if refused.is_empty() {
        Ok(())
    } else {
        Err(DefaultAppError::Refused(refused))
    }
}
