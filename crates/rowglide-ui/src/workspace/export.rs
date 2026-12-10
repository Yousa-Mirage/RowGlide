//! Exporting the displayed tab's complete result to a file the user chooses.
//!
//! Browse exports every row of the applied search, filters and sort, not only the
//! displayed page; SQL exports run the last executed statement again. The backend
//! writes the file off the GUI thread; this module owns the save dialog, the single
//! running export and its status text.

use super::{TabMode, Workspace};
use crate::i18n::{query_error, tr, tr_string};
use gpui_kit::component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
};
use gpui_kit::*;
use rowglide_core::{Cancellation, ExportFormat, Query, QueryError};
use std::path::{Path, PathBuf};

/// Lifecycle of the one export that may run; a newer export cancels its predecessor.
#[derive(Default)]
pub(super) struct ExportState {
    /// Cancels the running copy; replaced by a fresh token for each export.
    cancel: Cancellation,
    /// Identity of the newest export; completions of older ones change nothing.
    generation: u64,
    /// Owns the save dialog and completion of the newest export.
    task: Option<Task<()>>,
    /// True from choosing a destination until the copy succeeds, fails or is cancelled.
    pub(super) running: bool,
    /// Progress or outcome shown in the status bar; `None` before the first export.
    pub(super) message: Option<String>,
}

impl Drop for ExportState {
    /// Stop a running copy when the workspace closes; the partial file is removed.
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Workspace {
    /// The request an export of the displayed tab writes, or `None` when there is none.
    ///
    /// Browse uses the applied query (its Limit and Offset are ignored by the backend);
    /// SQL uses the last executed statement, not the editor draft. A changed source has
    /// nothing current to export.
    fn export_query(&self) -> Option<Query> {
        let tab = self.active_tab()?;
        if tab.changed || self.reload.source == Some(tab.source.id) {
            return None;
        }
        match tab.mode {
            TabMode::Browse => Some(Query::Browse(tab.browse.clone())),
            TabMode::Sql => tab
                .last_sql
                .clone()
                .map(|text| Query::sql(tab.source.id, text)),
        }
    }

    /// Toolbar button whose menu offers each export format.
    ///
    /// Disabled while an export runs or when the displayed tab has nothing to export.
    /// Choosing a format opens the save dialog through [`Self::export`].
    pub(super) fn export_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let sql = self
            .active_tab()
            .is_some_and(|tab| tab.mode == TabMode::Sql);
        let view = cx.weak_entity();
        Button::new("export")
            .small()
            .label(tr!("export.button"))
            .tooltip(if sql {
                tr!("export.tooltip_sql")
            } else {
                tr!("export.tooltip_browse")
            })
            .disabled(self.export.running || self.export_query().is_none())
            .dropdown_menu(move |mut menu, _, _| {
                for format in ExportFormat::ALL {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(format_label(format)).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| this.export(format, window, cx));
                        },
                    ));
                }
                menu
            })
    }

    /// Status-bar button cancelling the running export, or `None` when none runs.
    pub(super) fn cancel_export_button(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        self.export.running.then(|| {
            Button::new("cancel-export")
                .small()
                .ghost()
                .label(tr!("export.cancel"))
                .on_click(cx.listener(|this, _, _, cx| this.cancel_export(cx)))
        })
    }

    /// Ask for a destination, then write the displayed tab's complete result in `format`.
    ///
    /// The dialog starts in the source's folder with a name derived from the source.
    /// Dismissing it changes nothing. The copy runs on a background thread; its outcome
    /// (rows written, a localized error or cancellation) replaces the status message.
    /// Starting another export cancels this one. Nothing happens without a current
    /// result to export.
    pub(super) fn export(&mut self, format: ExportFormat, _: &mut Window, cx: &mut Context<Self>) {
        let Some(query) = self.export_query() else {
            return;
        };
        let Some(tab) = self.active_tab() else {
            return;
        };
        let (folder, name) = suggestion(
            tab.source.path.as_deref(),
            &tab.source.name,
            tab.mode,
            format,
        );
        self.export.cancel.cancel();
        self.export.cancel = Cancellation::default();
        self.export.generation += 1;
        self.export.running = false;
        let (cancel, generation) = (self.export.cancel.clone(), self.export.generation);
        let backend = self.backend.clone();
        let picked = cx.prompt_for_new_path(&folder, Some(&name));
        self.export.task = Some(cx.spawn(async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.export.generation == generation {
                            this.export.message =
                                Some(tr_string!("errors.picker", error = format!("{error:?}")));
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let file = path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            let started = this.update(cx, |this, cx| {
                if this.export.generation != generation || cancel.check().is_err() {
                    return false;
                }
                this.export.running = true;
                this.export.message = Some(tr_string!("export.running", file = file.clone()));
                cx.notify();
                true
            });
            if !matches!(started, Ok(true)) {
                return;
            }
            let worker_cancel = cancel.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move { backend.export(query, &path, format, worker_cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.export.generation != generation {
                    return;
                }
                this.export.running = false;
                this.export.message = Some(match outcome {
                    Ok(rows) => tr_string!("export.done", rows = rows, file = file),
                    Err(QueryError::Cancelled) => tr_string!("export.cancelled"),
                    Err(error) => tr_string!("export.failed", error = query_error(&error)),
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Cancel the running export; the backend removes its partial file and the
    /// completion reports the cancellation. Does nothing when no export runs.
    pub(super) fn cancel_export(&mut self, cx: &mut Context<Self>) {
        if self.export.running {
            self.export.cancel.cancel();
            cx.notify();
        }
    }
}

/// Menu label of an export format.
fn format_label(format: ExportFormat) -> SharedString {
    match format {
        ExportFormat::Csv => tr!("export.csv"),
        ExportFormat::Parquet => tr!("export.parquet"),
        ExportFormat::JsonLines => tr!("export.jsonl"),
    }
}

/// Folder and file name the save dialog starts with.
///
/// The folder is the one containing `path` (a file or a dataset folder), or the
/// current directory for sources without a path. The name is the source name without
/// its data and compression extensions, then `_export` for Browse or `_query` for SQL,
/// then the format's extension.
fn suggestion(
    path: Option<&Path>,
    name: &str,
    mode: TabMode,
    format: ExportFormat,
) -> (PathBuf, String) {
    let folder = path
        .and_then(Path::parent)
        .filter(|folder| !folder.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut stem = Path::new(name);
    while let Some(extension) = stem.extension().and_then(|extension| extension.to_str())
        && [
            "parquet", "pq", "csv", "tsv", "jsonl", "ndjson", "json", "gz", "zst",
        ]
        .contains(&extension.to_ascii_lowercase().as_str())
        && let Some(shorter) = stem.file_stem()
    {
        stem = Path::new(shorter);
    }
    let stem = stem.to_string_lossy();
    let stem = if stem.is_empty() { "rowglide" } else { &stem };
    let suffix = match mode {
        TabMode::Browse => "export",
        TabMode::Sql => "query",
    };
    (folder, format!("{stem}_{suffix}.{}", format.extension()))
}

#[cfg(test)]
mod tests {
    use super::{TabMode, suggestion};
    use crate::workspace::tests::fixture_with;
    use gpui_kit::{AppContext, TestAppContext};
    use rowglide_core::{
        Backend, BatchCursor, Cancellation, ExportFormat, MockBackend, Query, QueryError, Source,
    };
    use std::{
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };

    /// Mock sources and queries whose export records each request and writes a marker
    /// file; a destination named `cancelled.csv` reports a cancelled copy instead.
    #[derive(Default)]
    struct Recorder {
        /// Requests in the order the backend received them.
        exports: Mutex<Vec<(Query, PathBuf, ExportFormat)>>,
    }

    impl Backend for Recorder {
        /// Expose the mock backend's sources.
        fn sources(&self) -> Vec<Source> {
            MockBackend.sources()
        }

        /// Delegate queries to the mock backend.
        fn query(
            &self,
            query: Query,
            cancellation: Cancellation,
        ) -> Result<Box<dyn BatchCursor>, QueryError> {
            MockBackend.query(query, cancellation)
        }

        /// Record the request, then write a marker file and report 42 rows, or report a
        /// cancellation for `cancelled.csv`.
        fn export(
            &self,
            query: Query,
            path: &Path,
            format: ExportFormat,
            cancel: Cancellation,
        ) -> Result<u64, QueryError> {
            cancel.check()?;
            self.exports
                .lock()
                .map_err(|_| QueryError::internal("Recorder lock was poisoned"))?
                .push((query, path.to_owned(), format));
            if path.ends_with("cancelled.csv") {
                return Err(QueryError::Cancelled);
            }
            std::fs::write(path, "exported")?;
            Ok(42)
        }
    }

    /// Browse exports the applied query to the chosen file and reports the rows; a newer
    /// export supersedes an unanswered one; cancellation is reported; SQL mode without
    /// an executed statement offers nothing to export.
    #[gpui_kit::test]
    fn export_runs_in_background_and_reports(cx: &mut TestAppContext) {
        let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
            let temp = tempfile::tempdir()?;
            let recorder = Arc::new(Recorder::default());
            let (window, view) = fixture_with(cx, recorder.clone())?;
            cx.update_window(window, |_, window, cx| {
                view.update(cx, |this, cx| {
                    this.export(ExportFormat::Csv, window, cx);
                    this.export(ExportFormat::Parquet, window, cx);
                });
            })?;
            // The first dialog belongs to the superseded export: its answer is ignored.
            cx.simulate_new_path_selection(|_| Some(temp.path().join("stale.csv")));
            cx.simulate_new_path_selection(|folder| {
                assert_eq!(folder, Path::new("."));
                Some(temp.path().join("out.parquet"))
            });
            cx.run_until_parked();
            let exports = recorder
                .exports
                .lock()
                .map_err(|_| "Recorder lock was poisoned")?
                .clone();
            assert_eq!(exports.len(), 1);
            let (query, path, format) = &exports[0];
            assert!(matches!(query, Query::Browse(_)));
            assert_eq!(path, &temp.path().join("out.parquet"));
            assert_eq!(*format, ExportFormat::Parquet);
            assert_eq!(std::fs::read_to_string(path)?, "exported");
            assert!(!temp.path().join("stale.csv").exists());
            cx.update(|cx| {
                let state = &view.read(cx).export;
                assert!(!state.running);
                assert_eq!(
                    state.message.as_deref(),
                    Some(
                        crate::i18n::tr_string!("export.done", rows = 42, file = "out.parquet")
                            .as_str()
                    )
                );
            });

            cx.update_window(window, |_, window, cx| {
                view.update(cx, |this, cx| this.export(ExportFormat::Csv, window, cx));
            })?;
            cx.simulate_new_path_selection(|_| Some(temp.path().join("cancelled.csv")));
            cx.run_until_parked();
            cx.update(|cx| {
                let state = &view.read(cx).export;
                assert!(!state.running);
                assert_eq!(
                    state.message.as_deref(),
                    Some(crate::i18n::tr_string!("export.cancelled").as_str())
                );
            });

            // Cancelling acts only on a running export.
            cx.update(|cx| {
                view.update(cx, |this, cx| {
                    let token = this.export.cancel.clone();
                    this.cancel_export(cx);
                    assert!(token.check().is_ok());
                    this.export.running = true;
                    this.cancel_export(cx);
                    assert!(token.check().is_err());
                    this.export.running = false;
                });
            });

            cx.update_window(window, |_, window, cx| {
                view.update(cx, |this, cx| {
                    this.current_mut().mode = TabMode::Sql;
                    this.current_mut().last_sql = None;
                    assert!(this.export_query().is_none());
                    this.export(ExportFormat::Csv, window, cx);
                });
            })?;
            assert!(!cx.did_prompt_for_new_path());
            Ok(())
        })();
        assert!(outcome.is_ok(), "{outcome:?}");
    }

    /// Names drop data and compression extensions and mark the mode; the folder is the
    /// source's parent, or the current directory without a path.
    #[test]
    fn suggested_destination() {
        assert_eq!(
            suggestion(
                Some(Path::new("/data/sales.csv.gz")),
                "sales.csv.gz",
                TabMode::Browse,
                ExportFormat::Parquet
            ),
            (PathBuf::from("/data"), "sales_export.parquet".into())
        );
        assert_eq!(
            suggestion(
                Some(Path::new("/data/events")),
                "events",
                TabMode::Sql,
                ExportFormat::JsonLines
            ),
            (PathBuf::from("/data"), "events_query.jsonl".into())
        );
        assert_eq!(
            suggestion(None, "v1.2.parquet", TabMode::Browse, ExportFormat::Csv),
            (PathBuf::from("."), "v1.2_export.csv".into())
        );
    }
}
