//! Checking for a newer RowGlide release from the Help menu or at startup.
//!
//! The release feed is injected by the application, so this module never chooses a
//! network client and tests use fixed feeds. Lookups run on the background executor;
//! each check gets a request number and only the newest check may show its outcome,
//! so a slow earlier answer never replaces a later one. A lookup cannot be interrupted
//! once started, but the feed bounds it with a timeout and its outcome is dropped when
//! a newer check started or the window closed. Nothing is downloaded or installed: a
//! newer release offers its release page in the browser.

use crate::i18n::{tr, tr_string};
use gpui_kit::component::{WindowExt, notification::Notification};
use gpui_kit::*;
use rowglide_core::{ReleaseFeed, Setting, UpdateError, UpdateStatus, check_for_update};
use std::sync::Arc;

/// Look up the latest release now and report the outcome, including "up to date" and
/// failures.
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

/// Application-global update-check state.
struct Updates {
    /// Injected source of the latest release.
    feed: Arc<dyn ReleaseFeed>,
    /// Whether a check runs when the main window opens; off unless the user enabled it.
    automatic: bool,
    /// Number of the most recently started check; older outcomes are discarded.
    request: u64,
}

impl Global for Updates {}

/// Install `feed`, load the saved startup-check choice and, on the first call,
/// register `CheckForUpdates` as an application action, so the menu item works while
/// any window (or none) has focus. Call after the preference store is installed;
/// sessions without this call have no checks and the option off. Later calls replace
/// the feed and reload the choice.
pub(crate) fn init(feed: Arc<dyn ReleaseFeed>, cx: &mut App) {
    if !cx.has_global::<Updates>() {
        // Deferred: an action dispatched inside a window holds that window, which the
        // check must update to show its notification.
        cx.on_action(|_: &CheckForUpdates, cx| cx.defer(check_in_front));
    }
    let automatic = crate::preferences::get(cx)
        .read(Setting::UpdateCheck)
        .is_some_and(|value| value == ENABLED);
    cx.set_global(Updates {
        feed,
        automatic,
        request: 0,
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
/// the failure, and first shows a short notification that it started. An automatic
/// check shows only a newer release and logs failures to stderr, so being offline at
/// startup does not interrupt. Supersedes any check still running. Without `init`
/// this does nothing.
pub(crate) fn check(manual: bool, window: &mut Window, cx: &mut App) {
    if !cx.has_global::<Updates>() {
        return;
    }
    let updates = cx.global_mut::<Updates>();
    updates.request += 1;
    let request = updates.request;
    let feed = updates.feed.clone();
    if manual {
        window.push_notification(Notification::info(tr!("updates.checking")), cx);
    }
    let lookup = cx
        .background_executor()
        .spawn(async move { check_for_update(feed.as_ref(), env!("CARGO_PKG_VERSION")) });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let outcome = lookup.await;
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

/// Show the outcome of a check in `window`: a dialog offering the release page for a
/// newer release; for manual checks also a dialog for "up to date" or the failure.
fn present(
    outcome: Result<UpdateStatus, UpdateError>,
    manual: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let current = env!("CARGO_PKG_VERSION");
    match outcome {
        Ok(UpdateStatus::Available(release)) => {
            let mut message = tr_string!(
                "updates.available",
                current = current,
                latest = release.version
            );
            if !release.notes.is_empty() {
                message.push_str("\n\n");
                message.push_str(&release.notes);
            }
            let message = SharedString::from(message);
            let title =
                SharedString::from(tr_string!("updates.available_title", name = release.name));
            let page = release.page;
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let page = page.clone();
                dialog
                    .title(title.clone())
                    .description(message.clone())
                    .ok_text(tr!("updates.open_page"))
                    .show_cancel(true)
                    .cancel_text(tr!("updates.later"))
                    .on_ok(move |_, _, cx| {
                        cx.open_url(&page);
                        true
                    })
            });
        }
        Ok(UpdateStatus::UpToDate { latest }) if manual => {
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
        Err(error) if manual => {
            let message = SharedString::from(error_message(&error));
            window.open_alert_dialog(cx, move |dialog, _, _| {
                dialog
                    .title(tr!("updates.failed_title"))
                    .description(message.clone())
                    .ok_text(tr!("files.text_columns_ok"))
            });
        }
        Err(error) => eprintln!("automatic update check failed: {error}"),
        Ok(UpdateStatus::UpToDate { .. }) => {}
    }
}

/// Translated explanation of why the latest release could not be determined.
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
    }
}
