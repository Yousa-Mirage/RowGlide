//! Low-frequency metadata checks and explicit, transactional source reloads.

#[cfg(test)]
mod tests;

use super::{
    Status, Workspace,
    state::{TabMode, TabState},
};
use crate::i18n::tr;
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable, WindowExt, button::Button, notification::Notification,
};
use gpui_kit::*;
use rowglide_core::{Cancellation, FileProblem, QueryError, Source, SourceEncoding, SourceFormat};
use std::time::Duration;

/// Explicit source reload lifecycle plus invalidation of background metadata samples.
#[derive(Default)]
pub(super) struct ReloadState {
    /// Reload completion; old visible results survive until it succeeds.
    pub(super) task: Option<Task<()>>,
    /// Cancels pending engine admission when reloading stops or the workspace closes.
    pub(super) cancel: Cancellation,
    /// Source ID being reloaded; prevents duplicate reloads and handles tab closure.
    pub(super) source: Option<usize>,
    /// Invalidates metadata samples started before a reload or source closure.
    pub(super) revision: u64,
}

/// Stable notification identity for a failed explicit reload.
struct ReloadFailure;

impl Workspace {
    /// Check all live, unchanged sources serially every three seconds off the GUI thread.
    /// No engine permit, file reads or per-tab task is required. Revision checks discard
    /// samples that overlap reload/closure. Dropping the workspace stops future polls.
    pub(super) fn watch_sources(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let Ok((backend, sources, revision)) = this.update(cx, |this, _| {
                    (
                        this.backend.clone(),
                        this.tabs
                            .iter()
                            .filter(|tab| !tab.changed)
                            .map(|tab| tab.source.id)
                            .collect::<Vec<_>>(),
                        this.reload.revision,
                    )
                }) else {
                    break;
                };
                let changed = cx
                    .background_executor()
                    .spawn(async move {
                        sources
                            .into_iter()
                            .filter(|id| {
                                // A failed check also means freshness cannot be guaranteed.
                                backend.source_changed(*id).unwrap_or(true)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        if this.reload.revision == revision {
                            this.mark_changed(&changed, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    /// Latch warnings per source and cancel reads while preserving retained data.
    ///
    /// The active tab's displayed mode cancels through the normal UI path; its other
    /// mode and hidden changed tabs stop their requests directly. Closed IDs and repeated
    /// samples do nothing; inactive tabs keep their own warning.
    pub(super) fn mark_changed(&mut self, sources: &[usize], cx: &mut Context<Self>) {
        let mut active_changed = false;
        let stamp = self.next_generation();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if sources.contains(&tab.source.id) && !tab.changed {
                tab.changed = true;
                if index == self.active_tab {
                    active_changed = true;
                    tab.stop_mode(tab.mode.other(), stamp);
                } else {
                    tab.stop_mode(TabMode::Browse, stamp);
                    tab.stop_mode(TabMode::Sql, stamp);
                }
            }
        }
        if active_changed {
            if self.busy() {
                self.cancel(cx);
            }
            self.close_file_info(cx);
        }
        if !sources.is_empty() {
            cx.notify();
        }
    }

    /// Display a persistent, nonmodal freshness warning independent of query/clipboard status.
    pub(super) fn render_source_warning(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_4()
            .py_1()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_3()
            .bg(cx.theme().muted)
            .text_color(cx.theme().foreground)
            .text_sm()
            .child(div().flex_1().child(tr!("files.changed")))
            .child(
                Button::new("reload-source")
                    .small()
                    .label(if self.reload.source.is_some() {
                        tr!("files.reload.source")
                    } else {
                        tr!("files.reload")
                    })
                    .disabled(self.reload.source.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.reload_source(window, cx))),
            )
    }

    /// Reinspect the active source in the background and replace its sessions only on success.
    /// Failure preserves old results and the warning and shows a short notification that
    /// fades out after five seconds. Successful reload starts a fresh Browse
    /// page and keeps the SQL draft, but never automatically reruns user SQL. Closed tabs and
    /// cancelled reloads cannot be recreated by a late completion.
    pub(super) fn reload_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() || self.reload.source.is_some() {
            return;
        }
        self.reinspect(Reinspect::Reload, window, cx);
    }

    /// Repair a CSV/TSV scan that failed in a way rereading the source can fix.
    ///
    /// `Repair::Text` rereads columns whose values do not fit their inferred types as
    /// text; `Repair::Encoding` detects the encoding again from every byte after text
    /// past the opening sample turned out not to be UTF-8; `Repair::Padding` reads rows
    /// with fewer fields than the header with NULL in the missing columns;
    /// `Repair::Widen` scans the whole file for its widest row and keeps fields past the
    /// header in extra columns;
    /// `Repair::LongLines` raises the line limit. Each runs through the reload
    /// lifecycle; on success the tab is rebuilt (keeping its mode and SQL draft), a fresh
    /// Browse page loads and, for repairs that change what the data shows, a warning
    /// dialog explains the change. When nothing changes, or the active tab is not an
    /// unchanged delimited source that is free to reinspect (for encodings: one read as
    /// UTF-8; for padding or long lines: one not doing so yet; for extra columns: one not
    /// yet scanned for its widest row), the scan
    /// failure from `trigger` is reported as before.
    pub(super) fn repair(
        &mut self,
        repair: Repair,
        trigger: Trigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let eligible = self.reload.source.is_none()
            && self.active_tab().is_some_and(|tab| {
                !tab.changed
                    && tab.source.format.is_text()
                    && match repair {
                        Repair::Text => !tab.source.whole_types,
                        Repair::Encoding => tab
                            .source
                            .encoding
                            .is_some_and(|encoding| encoding.encoding.is_utf8()),
                        Repair::Padding => {
                            tab.source.format.is_delimited() && !tab.source.null_padding
                        }
                        Repair::Widen => {
                            tab.source.format.is_delimited() && !tab.source.widest_row_scanned
                        }
                        Repair::LongLines => !tab.source.long_lines,
                    }
            });
        if eligible {
            self.reinspect(Reinspect::Repair(repair, trigger), window, cx);
        } else {
            self.report_repair_failure(self.active_tab, trigger, None, cx);
        }
    }

    /// Shared reload and repair lifecycle for the active source; see the callers.
    ///
    /// Saves and stops the active tab's work, runs the backend call off the GUI thread
    /// and keeps the old results visible meanwhile. A late completion for a closed tab or
    /// a cancelled run is discarded.
    fn reinspect(&mut self, cause: Reinspect, window: &mut Window, cx: &mut Context<Self>) {
        window.remove_notification::<ReloadFailure>(cx);
        self.save_session(cx);
        // Work against the old registration must not land after the source is replaced.
        self.stop_requests(self.active_tab);
        self.close_file_info(cx);
        let Some(source) = self.active_tab().map(|tab| tab.source.id) else {
            return;
        };
        /// Backend call made for a cause, copied into the worker.
        #[derive(Clone, Copy)]
        enum Call {
            /// `Backend::reload`.
            Reload,
            /// `Backend::text_fallback`.
            Text,
            /// `Backend::redetect_encoding`.
            Redetect,
            /// `Backend::pad_rows`.
            Pad,
            /// `Backend::widen_rows`.
            Widen,
            /// `Backend::read_long_lines`.
            LongLines,
        }
        let (call, status) = match &cause {
            Reinspect::Reload => (Call::Reload, None),
            Reinspect::Repair(Repair::Text, _) => (Call::Text, Some("files.retyping")),
            Reinspect::Repair(Repair::Encoding, _) => (Call::Redetect, Some("files.redetecting")),
            Reinspect::Repair(Repair::Padding, _) => (Call::Pad, Some("files.padding")),
            Reinspect::Repair(Repair::Widen, _) => (Call::Widen, Some("files.widening")),
            Reinspect::Repair(Repair::LongLines, _) => (Call::LongLines, Some("files.long_lines")),
        };
        self.reload.source = Some(source);
        self.reload.revision += 1;
        self.reload.cancel = Cancellation::default();
        let cancel = self.reload.cancel.clone();
        let backend = self.backend.clone();
        self.reload.task = Some(cx.spawn_in(window, async move |this, cx| {
            let worker_cancel = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    match call {
                        Call::Reload => backend.reload(source, worker_cancel),
                        Call::Text => backend.text_fallback(source, worker_cancel),
                        Call::Redetect => backend.redetect_encoding(source, worker_cancel),
                        Call::Pad => backend.pad_rows(source, worker_cancel),
                        Call::Widen => backend.widen_rows(source, worker_cancel),
                        Call::LongLines => backend.read_long_lines(source, worker_cancel),
                    }
                })
                .await;
            if cancel.check().is_err() {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload.revision += 1;
                this.reload.source = None;
                let Some(index) = this.tabs.iter().position(|tab| tab.source.id == source) else {
                    return;
                };
                match (result, cause) {
                    (Ok(source), Reinspect::Reload) => {
                        let added = source.extra_columns > this.tabs[index].source.extra_columns;
                        let name = source.name.clone();
                        this.replace_source(index, source, false, window, cx);
                        if added {
                            show_extra_columns(&[name], true, window, cx);
                        }
                    }
                    (Ok(source), Reinspect::Repair(Repair::Text, trigger))
                        if source.format == SourceFormat::JsonLines =>
                    {
                        let old = &this.tabs[index].source;
                        if source.whole_types && !old.whole_types {
                            let retyped = retyped_columns(&old.schema, &source.schema);
                            this.replace_source(index, source, true, window, cx);
                            show_whole_types(&retyped, window, cx);
                        } else {
                            this.report_repair_failure(index, trigger, None, cx);
                        }
                    }
                    (Ok(source), Reinspect::Repair(Repair::Text, trigger)) => {
                        let before = &this.tabs[index].source.text_columns;
                        let added = source
                            .text_columns
                            .iter()
                            .filter(|name| !before.contains(name))
                            .cloned()
                            .collect::<Vec<_>>();
                        if added.is_empty() {
                            this.report_repair_failure(index, trigger, None, cx);
                        } else {
                            this.replace_source(index, source, true, window, cx);
                            show_text_columns(&added, window, cx);
                        }
                    }
                    (Ok(source), Reinspect::Repair(Repair::Encoding, trigger)) => {
                        let before = this.tabs[index].source.encoding.map(|e| e.encoding);
                        match source.encoding {
                            Some(found) if Some(found.encoding) != before => {
                                this.replace_source(index, source, true, window, cx);
                                show_encoding_found(found, window, cx);
                            }
                            _ => this.report_repair_failure(index, trigger, None, cx),
                        }
                    }
                    (Ok(source), Reinspect::Repair(Repair::Padding, trigger)) => {
                        if source.null_padding && !this.tabs[index].source.null_padding {
                            this.replace_source(index, source, true, window, cx);
                            show_padding(window, cx);
                        } else {
                            this.report_repair_failure(index, trigger, None, cx);
                        }
                    }
                    (Ok(source), Reinspect::Repair(Repair::Widen, trigger)) => {
                        if source.extra_columns > this.tabs[index].source.extra_columns {
                            let name = source.name.clone();
                            this.replace_source(index, source, true, window, cx);
                            show_extra_columns(&[name], true, window, cx);
                        } else {
                            this.report_repair_failure(index, trigger, None, cx);
                        }
                    }
                    (Ok(source), Reinspect::Repair(Repair::LongLines, trigger)) => {
                        // Only the line limit changes, not the data shown: no dialog.
                        if source.long_lines && !this.tabs[index].source.long_lines {
                            this.replace_source(index, source, true, window, cx);
                        } else {
                            this.report_repair_failure(index, trigger, None, cx);
                        }
                    }
                    (Err(error), Reinspect::Reload) => {
                        this.tabs[index].changed = true;
                        // Fades out after 5 s; the changed-file banner keeps offering reload.
                        this.notify_failure("errors.reload_one", index, &error, window, cx);
                    }
                    (Err(error), Reinspect::Repair(_, trigger)) => {
                        this.report_repair_failure(index, trigger, Some(error), cx);
                    }
                }
                cx.notify();
            });
        }));
        // Move the saved snapshot back to the table while inspection runs.
        self.restore_session(window, cx);
        if let Some(key) = status {
            self.error = false;
            self.status = Status::Message(key);
        }
        cx.notify();
    }

    /// Show a short failure notification titled with the translation `title`, which
    /// names the source of the tab at `index`; it fades out after five seconds.
    fn notify_failure(
        &self,
        title: &'static str,
        index: usize,
        error: &QueryError,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.push_notification(
            Notification::error(crate::i18n::brief(&crate::i18n::query_error(error)))
                .title(crate::i18n::tr_string!(
                    title,
                    name = self.tabs[index].source.name.as_str()
                ))
                .id::<ReloadFailure>(),
            cx,
        );
    }

    /// Replace the tab at `index` with a fresh session for the reinspected `source`.
    ///
    /// The SQL draft survives (edits made meanwhile are saved first for the active tab);
    /// `keep_mode` also keeps Browse/SQL mode. The active tab restores the new session,
    /// which loads its first Browse page, and takes focus.
    fn replace_source(
        &mut self,
        index: usize,
        source: Source,
        keep_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Capture edits made while inspection ran, including the active SQL draft.
        if index == self.active_tab {
            self.save_session(cx);
        }
        let sql = self.tabs[index].sql.clone();
        let mode = self.tabs[index].mode;
        self.tabs[index] = TabState::new(source);
        self.tabs[index].sql = sql;
        if keep_mode {
            self.tabs[index].mode = mode;
        }
        if index == self.active_tab {
            self.restore_session(window, cx);
            self.focus_content(window, cx);
        }
    }

    /// Show why a repair changed nothing, on the tab at `index` if it is active.
    ///
    /// A Browse trigger reports `error` (the repair's own failure) or else the original
    /// scan failure, keeping the previous page. A SQL trigger leaves the failed result,
    /// which already shows its error, unless the repair itself failed.
    fn report_repair_failure(
        &mut self,
        index: usize,
        trigger: Trigger,
        error: Option<QueryError>,
        cx: &mut Context<Self>,
    ) {
        if index != self.active_tab {
            return;
        }
        match (trigger, error) {
            (Trigger::Browse(original), error) if !self.sql_open => {
                self.finish_query_error(error.unwrap_or(original), cx);
            }
            (Trigger::Sql, Some(error)) if self.sql_open => {
                self.error = true;
                self.status = Status::Error(error.into());
                cx.notify();
            }
            _ => {}
        }
    }
}

/// Why the active source is inspected again.
pub(super) enum Reinspect {
    /// The user asked to reload a changed file.
    Reload,
    /// A scan failure that rereading the CSV/TSV source can fix, and what failed.
    Repair(Repair, Trigger),
}

/// How a failed CSV/TSV scan is repaired by reading the source again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Repair {
    /// A value did not fit its column's inferred type: reread such columns as text.
    Text,
    /// Text read as UTF-8 was not UTF-8: detect the encoding from every byte.
    Encoding,
    /// A row had fewer fields than the header: pad short rows with NULL.
    Padding,
    /// A row had more fields than the current columns: find the widest row and keep
    /// every field past the header in extra columns.
    Widen,
    /// A line was longer than the default line limit: raise the limit.
    LongLines,
}

/// The scan whose failure started a repair.
pub(super) enum Trigger {
    /// A Browse page failed with this error, reported if the repair changes nothing.
    Browse(QueryError),
    /// A SQL result failed; its failed result stays visible if nothing changes.
    Sql,
}

/// Request from the SQL result observer, which has no window, to run a repair.
pub(super) struct RepairRequested(pub(super) Repair);

impl EventEmitter<RepairRequested> for Workspace {}

/// The repair that can fix a scan failing with `error`, if any: a CSV/TSV or JSON
/// Lines value that does not fit its inferred column type, text that is not valid
/// UTF-8, a row with fewer or more fields than the header, or a line or record longer
/// than the limit.
pub(super) fn repair_for(error: &QueryError) -> Option<Repair> {
    match error {
        QueryError::Unreadable {
            problem: FileProblem::CsvValue { .. } | FileProblem::JsonValue { .. },
            ..
        } => Some(Repair::Text),
        QueryError::Unreadable {
            problem: FileProblem::NotUtf8,
            ..
        } => Some(Repair::Encoding),
        QueryError::Unreadable {
            problem: FileProblem::CsvMissingColumns { .. },
            ..
        } => Some(Repair::Padding),
        QueryError::Unreadable {
            problem: FileProblem::CsvColumns { .. },
            ..
        } => Some(Repair::Widen),
        QueryError::Unreadable {
            problem: FileProblem::CsvLongLine { .. } | FileProblem::JsonLongLine,
            ..
        } => Some(Repair::LongLines),
        _ => None,
    }
}

/// Open a warning dialog saying the source was reread in the newly detected `found`
/// encoding, mentioning replaced bytes when the conversion was lossy.
fn show_encoding_found(found: SourceEncoding, window: &mut Window, cx: &mut App) {
    let mut message = crate::i18n::tr_string!("files.encoding_found", encoding = found.encoding);
    if found.lossy {
        message.push(' ');
        message.push_str(&crate::i18n::tr_string!("files.encoding_lossy"));
    }
    let message = SharedString::from(message);
    let title = SharedString::from(crate::i18n::tr_string!(
        "files.encoding_found_title",
        encoding = found.encoding
    ));
    window.open_alert_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .description(message.clone())
            .ok_text(tr!("files.text_columns_ok"))
    });
}

/// Open a warning dialog saying rows with missing columns are now read with NULL there,
/// after `Repair::Padding` rebuilt the tab.
fn show_padding(window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, |dialog, _, _| {
        dialog
            .title(tr!("files.padded_title"))
            .description(tr!("files.padded"))
            .ok_text(tr!("files.text_columns_ok"))
    });
}

/// Open a dialog saying rows of the sources named `names` have more fields than the
/// header and the extra fields are shown in added columns after the header's. Shown
/// once per opening, reload or repair that added such columns; `reset` adds that
/// Browse filters and sorting started over, as they do after a reload or repair.
pub(super) fn show_extra_columns(names: &[String], reset: bool, window: &mut Window, cx: &mut App) {
    let separator = crate::i18n::tr_string!("files.column_separator");
    let mut message =
        crate::i18n::tr_string!("files.extra_columns", names = names.join(&separator));
    if reset {
        message.push(' ');
        message.push_str(&crate::i18n::tr_string!("files.view_reset"));
    }
    let message = SharedString::from(message);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        dialog
            .title(tr!("files.extra_columns_title"))
            .description(message.clone())
            .ok_text(tr!("files.text_columns_ok"))
    });
}

/// Top-level columns of `after` whose type differs from the same-named column of
/// `before`, in `after`'s order; columns missing from `before` count as changed.
fn retyped_columns(before: &arrow_schema::Schema, after: &arrow_schema::Schema) -> Vec<String> {
    after
        .fields()
        .iter()
        .filter(|field| {
            before
                .field_with_name(field.name())
                .map_or(true, |old| old.data_type() != field.data_type())
        })
        .map(|field| field.name().clone())
        .collect()
}

/// Open a warning dialog saying a JSON Lines file's column types are now inferred from
/// every line, naming the `retyped` columns when any type changed.
fn show_whole_types(retyped: &[String], window: &mut Window, cx: &mut App) {
    let message = if retyped.is_empty() {
        crate::i18n::tr_string!("files.whole_types")
    } else {
        let separator = crate::i18n::tr_string!("files.column_separator");
        crate::i18n::tr_string!(
            "files.whole_types_columns",
            columns = retyped.join(&separator)
        )
    };
    let message = SharedString::from(message);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        dialog
            .title(tr!("files.whole_types_title"))
            .description(message.clone())
            .ok_text(tr!("files.text_columns_ok"))
    });
}

/// Open a warning dialog naming the CSV/TSV columns that are now read as text.
fn show_text_columns(columns: &[String], window: &mut Window, cx: &mut App) {
    let separator = crate::i18n::tr_string!("files.column_separator");
    let message = SharedString::from(crate::i18n::tr_string!(
        "files.text_columns",
        columns = columns.join(&separator)
    ));
    window.open_alert_dialog(cx, move |dialog, _, _| {
        dialog
            .title(tr!("files.text_columns_title"))
            .description(message.clone())
            .ok_text(tr!("files.text_columns_ok"))
    });
}
