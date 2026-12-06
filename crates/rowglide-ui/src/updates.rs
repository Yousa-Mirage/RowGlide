//! Checking for, downloading and installing a newer RowGlide release.
//!
//! The release feed is injected by the application, so this module never chooses a
//! network client and tests use fixed feeds. Lookups and downloads run on the
//! background executor. Each check gets a request number and only the newest check
//! may show its outcome, so a slow earlier answer never replaces a later one; a lookup
//! cannot be interrupted, but the feed bounds it with a timeout.
//!
//! A newer release that this installation can replace offers "Download and Install":
//! the download shows its progress in a dialog that can be cancelled or sent to the
//! background. Once the program is staged, the user restarts now or lets it install
//! when RowGlide quits. Installations that cannot replace themselves offer the release
//! page instead, with the reason.

use crate::i18n::{tr, tr_string};
use gpui_kit::component::{WindowExt, notification::Notification};
use gpui_kit::*;
use rowglide_core::{
    Cancellation, Release, ReleaseFeed, Setting, StagedUpdate, Unsupported, UpdateError,
    UpdateStatus, Version, check_for_update,
};
use std::{
    mem,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

/// Look up the latest release now and report the outcome, including "up to date" and
/// failures; while an update is downloading or ready, show that instead.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct CheckForUpdates;

/// Turn the automatic check at startup on or off and remember the choice.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct ToggleAutomaticCheck;

/// Value of `Setting::UpdateCheck` when the startup check is on; anything else is off.
const ENABLED: &str = "on";

/// Value of `Setting::UpdateCheck` when the startup check is off.
const DISABLED: &str = "off";

/// How often the progress dialog is redrawn while downloading.
const PROGRESS_REFRESH: Duration = Duration::from_millis(250);

/// Result of a lookup: the comparison and, for a newer release, whether this
/// installation can install it (`Err` gives the reason it cannot).
type Lookup = Result<(UpdateStatus, Option<Result<(), UpdateError>>), UpdateError>;

/// A download in progress.
struct Download {
    /// Number distinguishing this download from earlier ones.
    id: u64,
    /// Version being downloaded.
    version: Version,
    /// Release page, offered when the download fails.
    page: String,
    /// Bytes received so far, written by the download worker.
    received: Arc<AtomicU64>,
    /// Size of the release file, written by the worker once known (0 before).
    total: Arc<AtomicU64>,
    /// Stops the worker; it then reports `Cancelled` and removes partial files.
    cancel: Cancellation,
}

/// Where installing a newer release stands.
enum Install {
    /// Nothing downloaded or downloading.
    Idle,
    /// The release file is downloading.
    Downloading(Download),
    /// The new program is staged; it is installed on restart or when RowGlide quits.
    Ready(Box<dyn StagedUpdate>),
}

/// Application-global update state.
struct Updates {
    /// Injected source of releases and installer.
    feed: Arc<dyn ReleaseFeed>,
    /// Whether a check runs when the main window opens; off unless the user enabled it.
    automatic: bool,
    /// Number of the most recently started check; older outcomes are discarded.
    request: u64,
    /// Number of the most recently started download.
    downloads: u64,
    /// Installing state of a newer release.
    install: Install,
    /// Whether the progress dialog is open, so finishing closes it.
    progress_open: bool,
}

impl Global for Updates {}

/// Install `feed`, load the saved startup-check choice and, on the first call,
/// register `CheckForUpdates` as an application action (so the menu item works while
/// any window, or none, has focus) and the quit hook that installs a staged update.
/// Call after the preference store is installed; sessions without this call have no
/// checks and the option off. Later calls replace the feed, reload the choice and
/// drop any download state.
pub(crate) fn init(feed: Arc<dyn ReleaseFeed>, cx: &mut App) {
    if !cx.has_global::<Updates>() {
        // Deferred: an action dispatched inside a window holds that window, which the
        // check must update to show its notification.
        cx.on_action(|_: &CheckForUpdates, cx| cx.defer(check_in_front));
        cx.on_app_quit(|cx| {
            install_on_quit(cx);
            async {}
        })
        .detach();
    }
    let automatic = crate::preferences::get(cx)
        .read(Setting::UpdateCheck)
        .is_some_and(|value| value == ENABLED);
    cx.set_global(Updates {
        feed,
        automatic,
        request: 0,
        downloads: 0,
        install: Install::Idle,
        progress_open: false,
    });
}

/// Whether the startup check is on.
pub(crate) fn automatic(cx: &App) -> bool {
    cx.try_global::<Updates>()
        .is_some_and(|updates| updates.automatic)
}

/// Flip the startup check and persist it. Persistence failures are logged and leave
/// the new choice in effect for this run; without `init` nothing changes.
pub(crate) fn toggle_automatic(cx: &mut App) {
    if !cx.has_global::<Updates>() {
        return;
    }
    let updates = cx.global_mut::<Updates>();
    updates.automatic = !updates.automatic;
    let value = if updates.automatic { ENABLED } else { DISABLED };
    if let Err(error) = crate::preferences::get(cx).write(Setting::UpdateCheck, value) {
        eprintln!("failed to persist the update-check choice: {error}");
    }
}

/// Start a check whose outcome appears in `window`.
///
/// A manual check (`manual`) reports every outcome: a newer release, "up to date" or
/// the failure, and first shows a short notification that it started; while an
/// update is downloading or ready it shows that state instead of checking again. An
/// automatic check shows only a newer release and logs failures to stderr, so being
/// offline at startup does not interrupt. Supersedes any check still running.
/// Without `init` this does nothing.
pub(crate) fn check(manual: bool, window: &mut Window, cx: &mut App) {
    let Some(updates) = cx.try_global::<Updates>() else {
        return;
    };
    match updates.install {
        Install::Idle => {}
        Install::Downloading(_) if manual => return show_progress(window, cx),
        Install::Ready(_) if manual => return show_ready(window, cx),
        Install::Downloading(_) | Install::Ready(_) => return,
    }
    let updates = cx.global_mut::<Updates>();
    updates.request += 1;
    let request = updates.request;
    let feed = updates.feed.clone();
    if manual {
        window.push_notification(Notification::info(tr!("updates.checking")), cx);
    }
    let lookup = cx.background_executor().spawn(async move {
        let status = check_for_update(feed.as_ref(), env!("CARGO_PKG_VERSION"))?;
        let installable = match &status {
            UpdateStatus::Available(release) => Some(feed.installable(release)),
            UpdateStatus::UpToDate { .. } => None,
        };
        Ok((status, installable))
    });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let outcome: Lookup = lookup.await;
        // A closed window has nowhere to show the outcome; dropping it is intended.
        let _ = cx.update_window(handle, |_, window, cx| {
            let current = cx
                .try_global::<Updates>()
                .is_some_and(|updates| updates.request == request);
            if current {
                present(outcome, manual, window, cx);
            }
        });
    })
    .detach();
}

/// Start a manual check reported in the active window, or the first open window when
/// the application is in the background; does nothing without windows.
fn check_in_front(cx: &mut App) {
    let Some(handle) = cx.active_window().or_else(|| cx.windows().first().copied()) else {
        return;
    };
    // A window closing at this moment simply gets no check.
    let _ = handle.update(cx, |_, window, cx| check(true, window, cx));
}

/// Show the outcome of a check in `window`: a dialog for a newer release offering to
/// install it (or its release page when it cannot be installed here); for manual
/// checks also a dialog for "up to date" or the failure.
fn present(outcome: Lookup, manual: bool, window: &mut Window, cx: &mut App) {
    let current = env!("CARGO_PKG_VERSION");
    match outcome {
        Ok((UpdateStatus::Available(release), installable)) => {
            let installable = installable.unwrap_or(Err(UpdateError::NoPackage));
            let mut message = tr_string!(
                "updates.available",
                current = current,
                latest = release.version
            );
            if !release.notes.is_empty() {
                message.push_str("\n\n");
                message.push_str(&release.notes);
            }
            if let Err(reason) = &installable {
                message.push_str("\n\n");
                message.push_str(&tr_string!(
                    "updates.manual_only",
                    reason = error_message(reason)
                ));
            }
            let message = SharedString::from(message);
            let title =
                SharedString::from(tr_string!("updates.available_title", name = release.name));
            let installable = installable.is_ok();
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let release = release.clone();
                let dialog = dialog
                    .title(title.clone())
                    .description(message.clone())
                    .show_cancel(true)
                    .cancel_text(tr!("updates.later"));
                if installable {
                    dialog
                        .ok_text(tr!("updates.install"))
                        .on_ok(move |_, window, cx| {
                            let release = release.clone();
                            // After this dialog closes, so the progress dialog stays.
                            window.defer(cx, move |window, cx| start_download(release, window, cx));
                            true
                        })
                } else {
                    dialog
                        .ok_text(tr!("updates.open_page"))
                        .on_ok(move |_, _, cx| {
                            cx.open_url(&release.page);
                            true
                        })
                }
            });
        }
        Ok((UpdateStatus::UpToDate { latest }, _)) if manual => {
            let message = SharedString::from(tr_string!(
                "updates.up_to_date",
                current = current,
                latest = latest
            ));
            window.open_alert_dialog(cx, move |dialog, _, _| {
                dialog
                    .title(tr!("updates.up_to_date_title"))
                    .description(message.clone())
                    .ok_text(tr!("files.text_columns_ok"))
            });
        }
        Err(error) if manual => show_failure(tr!("updates.failed_title"), &error, None, window, cx),
        Err(error) => eprintln!("automatic update check failed: {error}"),
        Ok((UpdateStatus::UpToDate { .. }, _)) => {}
    }
}

/// Start downloading `release` and show its progress in `window`. While another
/// download runs or an update is ready, show that instead.
pub(crate) fn start_download(release: Release, window: &mut Window, cx: &mut App) {
    let Some(updates) = cx.try_global::<Updates>() else {
        return;
    };
    match updates.install {
        Install::Idle => {}
        Install::Downloading(_) => return show_progress(window, cx),
        Install::Ready(_) => return show_ready(window, cx),
    }
    let updates = cx.global_mut::<Updates>();
    updates.downloads += 1;
    let id = updates.downloads;
    let received = Arc::new(AtomicU64::new(0));
    let total = Arc::new(AtomicU64::new(0));
    let cancel = Cancellation::default();
    updates.install = Install::Downloading(Download {
        id,
        version: release.version.clone(),
        page: release.page.clone(),
        received: received.clone(),
        total: total.clone(),
        cancel: cancel.clone(),
    });
    let feed = updates.feed.clone();
    show_progress(window, cx);
    let work = cx.background_executor().spawn(async move {
        let progress = |bytes, size| {
            received.store(bytes, Ordering::Relaxed);
            total.store(size, Ordering::Relaxed);
        };
        feed.stage(&release, &progress, &cancel)
    });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(PROGRESS_REFRESH).await;
            if !cx.update(|cx| downloading(id, cx)) {
                break;
            }
            // The progress dialog reads the counters when it draws.
            let _ = cx.update_window(handle, |_, window, _| window.refresh());
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        let result = work.await;
        cx.update(|cx| finish_download(id, result, handle, cx));
    })
    .detach();
}

/// Whether download `id` is the one running.
fn downloading(id: u64, cx: &App) -> bool {
    cx.try_global::<Updates>().is_some_and(
        |updates| matches!(&updates.install, Install::Downloading(download) if download.id == id),
    )
}

/// Record the end of download `id` and report it in the window `handle`: offer the
/// restart for a staged update, a short notice for a cancellation, or the failure
/// with the release page. Results of downloads no longer running are dropped, which
/// removes their staged files.
fn finish_download(
    id: u64,
    result: Result<Box<dyn StagedUpdate>, UpdateError>,
    handle: AnyWindowHandle,
    cx: &mut App,
) {
    if !downloading(id, cx) {
        return;
    }
    let updates = cx.global_mut::<Updates>();
    let Install::Downloading(download) = mem::replace(&mut updates.install, Install::Idle) else {
        return;
    };
    let progress_open = mem::take(&mut updates.progress_open);
    let result = match result {
        Ok(staged) => {
            updates.install = Install::Ready(staged);
            Ok(())
        }
        Err(error) => Err(error),
    };
    // Without a window the outcome waits: a ready update still installs on quit.
    let _ = handle.update(cx, |_, window, cx| {
        if progress_open {
            window.close_dialog(cx);
        }
        match result {
            Ok(()) => show_ready(window, cx),
            Err(UpdateError::Cancelled) => {
                window.push_notification(Notification::info(tr!("updates.download_cancelled")), cx);
            }
            Err(error) => show_failure(
                tr!("updates.install_failed_title"),
                &error,
                Some(download.page),
                window,
                cx,
            ),
        }
    });
}

/// Open the dialog showing the running download's progress, with buttons to keep it
/// running in the background or cancel it. Its text is read from the counters each
/// time it draws.
fn show_progress(window: &mut Window, cx: &mut App) {
    let Some(updates) = cx.try_global::<Updates>() else {
        return;
    };
    if updates.progress_open || !matches!(updates.install, Install::Downloading(_)) {
        return;
    }
    cx.global_mut::<Updates>().progress_open = true;
    window.open_alert_dialog(cx, |dialog, _, cx| {
        let (title, text) = progress_text(cx);
        dialog
            .title(title)
            .description(text)
            .ok_text(tr!("updates.background"))
            .show_cancel(true)
            .cancel_text(tr!("updates.cancel_download"))
            .on_cancel(|_, _, cx| {
                cancel_download(cx);
                true
            })
            .on_close(|_, _, cx| {
                if cx.has_global::<Updates>() {
                    cx.global_mut::<Updates>().progress_open = false;
                }
            })
    });
}

/// Ask the running download to stop; it then reports `Cancelled` and removes its
/// partial files. Does nothing when nothing is downloading.
pub(crate) fn cancel_download(cx: &App) {
    if let Some(Updates {
        install: Install::Downloading(download),
        ..
    }) = cx.try_global::<Updates>()
    {
        download.cancel.cancel();
    }
}

/// Title and progress line of the running download, such as "12.3 MB of 40.1 MB
/// (31%)"; a finished download keeps the title with an empty line.
fn progress_text(cx: &App) -> (SharedString, SharedString) {
    let Some(Updates {
        install: Install::Downloading(download),
        ..
    }) = cx.try_global::<Updates>()
    else {
        return (tr!("updates.downloading_done"), SharedString::default());
    };
    let received = download.received.load(Ordering::Relaxed);
    let total = download.total.load(Ordering::Relaxed);
    let title = tr!("updates.downloading_title", version = download.version);
    let text = if total == 0 {
        tr!("updates.connecting")
    } else {
        tr!(
            "updates.downloaded_of",
            received = megabytes(received),
            total = megabytes(total),
            percent = received.saturating_mul(100) / total
        )
    };
    (title, text)
}

/// `bytes` in decimal megabytes with one decimal, such as `40.1 MB`.
fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.)
}

/// Open the dialog for a staged update: restart now, or install when RowGlide quits.
fn show_ready(window: &mut Window, cx: &mut App) {
    let Some(Updates {
        install: Install::Ready(staged),
        ..
    }) = cx.try_global::<Updates>()
    else {
        return;
    };
    let title = SharedString::from(tr_string!(
        "updates.ready_title",
        version = staged.version()
    ));
    window.open_alert_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .description(tr!("updates.ready"))
            .ok_text(tr!("updates.restart"))
            .show_cancel(true)
            .cancel_text(tr!("updates.at_quit"))
            .on_ok(|_, window, cx| {
                if let Err(error) = restart(cx) {
                    window.defer(cx, move |window, cx| {
                        show_failure(
                            tr!("updates.install_failed_title"),
                            &error,
                            None,
                            window,
                            cx,
                        )
                    });
                }
                true
            })
    });
}

/// Install the staged update, start the new program and quit. Does nothing when no
/// update is staged.
///
/// # Errors
///
/// Returns the install failure; the staged files are removed and RowGlide keeps
/// running the old program.
fn restart(cx: &mut App) -> Result<(), UpdateError> {
    let Some(staged) = take_staged(cx) else {
        return Ok(());
    };
    staged.install(true)?;
    cx.quit();
    Ok(())
}

/// Install a staged update without starting it, as RowGlide quits; failures are
/// logged and leave the old program in place.
pub(crate) fn install_on_quit(cx: &mut App) {
    if let Some(staged) = take_staged(cx)
        && let Err(error) = staged.install(false)
    {
        eprintln!("installing the downloaded update failed: {error}");
    }
}

/// Take the staged update out of the state, leaving it idle.
fn take_staged(cx: &mut App) -> Option<Box<dyn StagedUpdate>> {
    if !cx.has_global::<Updates>() {
        return None;
    }
    let updates = cx.global_mut::<Updates>();
    match mem::replace(&mut updates.install, Install::Idle) {
        Install::Ready(staged) => Some(staged),
        other => {
            updates.install = other;
            None
        }
    }
}

/// Open a dialog titled `title` explaining `error`; with a release `page`, its main
/// button opens that page.
fn show_failure(
    title: SharedString,
    error: &UpdateError,
    page: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let message = SharedString::from(error_message(error));
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let dialog = dialog.title(title.clone()).description(message.clone());
        match page.clone() {
            Some(page) => dialog
                .ok_text(tr!("updates.open_page"))
                .show_cancel(true)
                .cancel_text(tr!("updates.close"))
                .on_ok(move |_, _, cx| {
                    cx.open_url(&page);
                    true
                }),
            None => dialog.ok_text(tr!("files.text_columns_ok")),
        }
    });
}

/// Translated explanation of why a release could not be determined or installed.
fn error_message(error: &UpdateError) -> String {
    match error {
        UpdateError::Network(_) => tr_string!("updates.errors.network"),
        UpdateError::Timeout => tr_string!("updates.errors.timeout"),
        UpdateError::RateLimited => tr_string!("updates.errors.rate_limited"),
        UpdateError::NoRelease => tr_string!("updates.errors.no_release"),
        UpdateError::Status(status) => tr_string!("updates.errors.status", status = status),
        UpdateError::Json(_)
        | UpdateError::MissingField(_)
        | UpdateError::UntrustedPage(_)
        | UpdateError::InvalidVersion(_) => tr_string!("updates.errors.response"),
        UpdateError::TooLarge(_) => tr_string!("updates.errors.too_large"),
        UpdateError::NoPackage => tr_string!("updates.errors.no_package"),
        UpdateError::Unsupported(reason) => match reason {
            Unsupported::UnknownLocation => tr_string!("updates.errors.unknown_location"),
            Unsupported::NotBundled => tr_string!("updates.errors.not_bundled"),
            Unsupported::Translocated => tr_string!("updates.errors.translocated"),
            Unsupported::PackageMismatch => tr_string!("updates.errors.package_mismatch"),
        },
        UpdateError::NotWritable { path, .. } => {
            tr_string!("updates.errors.not_writable", path = path.display())
        }
        UpdateError::ChecksumUnavailable => tr_string!("updates.errors.checksum_unavailable"),
        UpdateError::ChecksumMismatch => tr_string!("updates.errors.checksum_mismatch"),
        UpdateError::SizeMismatch { .. } => tr_string!("updates.errors.size_mismatch"),
        UpdateError::PackageContents => tr_string!("updates.errors.package_contents"),
        UpdateError::Tool { program, detail } => {
            tr_string!("updates.errors.tool", program = program, detail = detail)
        }
        UpdateError::Io(error) => tr_string!("updates.errors.io", error = error),
        UpdateError::Cancelled => tr_string!("updates.download_cancelled"),
    }
}

/// Where installing stands, for tests: `"idle"`, `"downloading"` or `"ready"`.
#[cfg(test)]
pub(crate) fn install_state(cx: &App) -> &'static str {
    match cx.try_global::<Updates>().map(|updates| &updates.install) {
        Some(Install::Downloading(_)) => "downloading",
        Some(Install::Ready(_)) => "ready",
        Some(Install::Idle) | None => "idle",
    }
}
