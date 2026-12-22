//! Menu command that makes RowGlide the default program for its main formats.
//!
//! The application injects how the operating system is asked; this module runs it on the
//! background executor and explains the outcome in a dialog.

use crate::i18n::{tr, tr_string};
use gpui_kit::component::WindowExt;
use gpui_kit::*;
use rowglide_core::{DefaultApp, DefaultAppError, DefaultAppOutcome};
use std::sync::Arc;

/// Make RowGlide the default program for Parquet, CSV and JSON Lines files.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct MakeDefaultApp;

/// Application-global state of the command.
struct State {
    /// Injected access to the operating system's associations.
    system: Arc<dyn DefaultApp>,
    /// Whether a request is running; further ones are ignored until it ends.
    running: bool,
}

impl Global for State {}

/// Install `system` and register `MakeDefaultApp` as an application action, so the menu
/// item works whichever window has focus. Later calls only replace `system`.
pub(crate) fn init(system: Arc<dyn DefaultApp>, cx: &mut App) {
    if !cx.has_global::<State>() {
        // Deferred: an action dispatched inside a window holds that window, which the
        // outcome dialog must update.
        cx.on_action(|_: &MakeDefaultApp, cx| cx.defer(start));
    }
    cx.set_global(State {
        system,
        running: false,
    });
}

/// Ask the system in the background and show the outcome in the active window, or the
/// first one when RowGlide is in the background. Does nothing without windows or while
/// an earlier request, which may be waiting for a system confirmation, is running.
fn start(cx: &mut App) {
    let Some(handle) = cx.active_window().or_else(|| cx.windows().first().copied()) else {
        return;
    };
    let state = cx.global_mut::<State>();
    if state.running {
        return;
    }
    state.running = true;
    let system = state.system.clone();
    let request = cx
        .background_executor()
        .spawn(async move { system.make_default() });
    cx.spawn(async move |cx| {
        let outcome = request.await;
        cx.update(|cx| cx.global_mut::<State>().running = false);
        // A closed window has nowhere to show the outcome; dropping it is intended.
        let _ = cx.update_window(handle, |_, window, cx| present(outcome, window, cx));
    })
    .detach();
}

/// Explain `outcome` in a dialog of `window`; where the user must choose, its main button
/// opens the system settings page.
fn present(outcome: Result<DefaultAppOutcome, DefaultAppError>, window: &mut Window, cx: &mut App) {
    let (title, message, page) = match outcome {
        Ok(DefaultAppOutcome::Set) => (tr!("default_app.set_title"), tr!("default_app.set"), None),
        Ok(DefaultAppOutcome::ChooseInSettings { page }) => (
            tr!("default_app.choose_title"),
            tr!("default_app.choose"),
            Some(page),
        ),
        Err(error) => (
            tr!("default_app.failed_title"),
            error_message(&error).into(),
            None,
        ),
    };
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let dialog = dialog.title(title.clone()).description(message.clone());
        match page.clone() {
            Some(page) => dialog
                .ok_text(tr!("default_app.open_settings"))
                .show_cancel(true)
                .cancel_text(tr!("common.cancel"))
                .on_ok(move |_, _, cx| {
                    cx.open_url(&page);
                    true
                }),
            None => dialog.ok_text(tr!("files.text_columns_ok")),
        }
    });
}

/// Translated explanation of why the default program was not, or not fully, changed.
fn error_message(error: &DefaultAppError) -> String {
    match error {
        DefaultAppError::NotBundled => tr_string!("default_app.errors.not_bundled"),
        DefaultAppError::Refused(formats) => tr_string!(
            "default_app.errors.refused",
            formats = formats.join(&tr_string!("files.column_separator"))
        ),
        DefaultAppError::MissingTool(program) => {
            tr_string!("default_app.errors.missing_tool", program = program)
        }
        DefaultAppError::Tool { program, detail } => {
            tr_string!(
                "default_app.errors.tool",
                program = program,
                detail = detail
            )
        }
        DefaultAppError::Location => tr_string!("default_app.errors.location"),
        DefaultAppError::Unsupported => tr_string!("default_app.errors.unsupported"),
        DefaultAppError::Io(error) => tr_string!("default_app.errors.io", error = error),
    }
}
