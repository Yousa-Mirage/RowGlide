//! SQL result lifecycle and coalesced GUI updates; all disk work remains in core.

use super::Status;
use crate::i18n::tr_string;

use super::{Workspace, state::TabMode};
use gpui_kit::*;
use rowglide_core::{
    Cancellation, Query, QueryError, QueryResult, ResultLimits, ResultPhase, ResultSnapshot,
};
use std::{sync::Arc, time::Duration};

impl Workspace {
    /// Start continuous SQL generation and attach its cache to the active table.
    ///
    /// `cancel` is the active tab's SQL request token; cancelling it or the result stops
    /// generation even when the tab is hidden. Propagate startup errors to the query UI
    /// boundary; execution errors arrive in snapshots.
    pub(super) fn start_sql(
        &mut self,
        query: Query,
        cancel: Cancellation,
        cx: &mut Context<Self>,
    ) -> Result<(), QueryError> {
        let result = QueryResult::start(
            self.results.clone(),
            self.backend.clone(),
            query,
            cancel,
            ResultLimits::default(),
        )?;
        self.table.update(cx, |table, cx| {
            table.delegate_mut().sql_result = Some(Arc::new(result));
            cx.notify();
        });
        self.watch_sql(cx);
        Ok(())
    }

    /// Observe the active SQL cache through the existing GPUI executor without blocking it.
    ///
    /// The observer is owned by the tab's SQL request and is dropped when the tab is
    /// hidden, while generation continues; restoring the tab starts a new observer that
    /// resynchronizes from the latest snapshot. Request identity rejects old notifications.
    /// The observer remains active after EOF because scrolling can asynchronously recover
    /// evicted batches from disk.
    pub(super) fn watch_sql(&mut self, cx: &mut Context<Self>) {
        if !self
            .active_tab()
            .is_some_and(|tab| tab.mode == TabMode::Sql)
        {
            return;
        }
        let Some(result) = self.table.read(cx).delegate().sql_result.clone() else {
            return;
        };
        let request = self.request_key();
        let mut updates = result.subscribe();
        let task = cx.spawn(async move |this, cx| {
            loop {
                let snapshot = result.snapshot();
                let applied = this.update(cx, |this, cx| {
                    if request != this.request_key() {
                        return false;
                    }
                    this.set_busy(snapshot.phase == ResultPhase::Running);
                    this.error = matches!(snapshot.phase, ResultPhase::Failed(_));
                    // A CSV/TSV value that does not fit its inferred type, or text that is
                    // not UTF-8: reread the source, once per executed statement.
                    if let ResultPhase::Failed(error) = &snapshot.phase
                        && let Some(repair) = super::freshness::repair_for(error)
                        && let Some(tab) = this.active_tab_mut()
                        && !tab.sql_fallback_tried
                    {
                        tab.sql_fallback_tried = true;
                        cx.emit(super::freshness::RepairRequested(repair));
                    }
                    this.status = Status::Sql(snapshot.clone());
                    this.table.update(cx, |table, cx| {
                        let grid = table.delegate_mut();
                        let first_schema = grid
                            .sql_snapshot
                            .as_ref()
                            .and_then(|s| s.schema.as_ref())
                            .is_none()
                            && snapshot.schema.is_some();
                        // Keep existing rows visible while more batches are produced.
                        grid.loading =
                            snapshot.schema.is_none() && snapshot.phase == ResultPhase::Running;
                        grid.sql_snapshot = Some(snapshot);
                        if first_schema {
                            table.refresh(cx);
                            table.scroll_to_row(0, cx);
                        }
                        cx.notify();
                    });
                    this.size_columns(cx);
                    // Finish the original click after its batch arrives, without another click.
                    if let Some((row, col)) = this.inspector.pending_cell
                        && let Some((batch, local)) = this.table.read(cx).delegate().row(row)
                    {
                        this.inspector.selected = Some((
                            batch.schema().field(col).name().clone(),
                            batch.column(col).clone(),
                            local,
                        ));
                        this.inspector.pending_cell = None;
                        this.inspector.expand_defaults();
                    }
                    cx.notify();
                    true
                });
                if !matches!(applied, Ok(true)) {
                    break;
                }
                if !updates.changed().await {
                    break;
                }
                // Coalesce fast batch and cache events to avoid repainting for every batch.
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
            }
        });
        if let Some(tab) = self.active_tab_mut() {
            tab.sql_result.request.task = Some(task);
        }
    }
}

/// Describe generated rows without implying completeness before a successful terminal event.
///
/// Terminal phases append the result's frozen elapsed time. Running phases omit it, because
/// the status only refreshes when a batch arrives and a stale running time would mislead.
pub(super) fn status(snapshot: &ResultSnapshot) -> String {
    let rows = snapshot.rows;
    let elapsed = super::status::duration(snapshot.elapsed);
    match &snapshot.phase {
        ResultPhase::Running if snapshot.schema.is_none() => tr_string!("sql.executing"),
        ResultPhase::Running => tr_string!("sql.loading", rows = rows),
        ResultPhase::Complete => tr_string!("sql.complete", rows = rows, elapsed = elapsed),
        ResultPhase::Cancelled => tr_string!("sql.cancelled", rows = rows, elapsed = elapsed),
        ResultPhase::Failed(error) => {
            let error = crate::i18n::query_error(error);
            tr_string!("sql.failed", rows = rows, elapsed = elapsed, error = error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::status;
    use rowglide_core::{QueryError, ResultPhase, ResultSnapshot};

    /// Completion, cancellation and failure cannot share a misleading success label.
    #[test]
    fn terminal_status_marks_partial_results() {
        let mut snapshot = ResultSnapshot {
            schema: None,
            rows: 12000,
            phase: ResultPhase::Complete,
            memory_bytes: 0,
            disk_bytes: 0,
            elapsed: std::time::Duration::from_millis(1234),
        };
        assert_eq!(status(&snapshot), "12000 rows · Complete · 1.23 s");
        snapshot.phase = ResultPhase::Cancelled;
        assert!(status(&snapshot).contains("Partial result"));
        assert!(status(&snapshot).ends_with("1.23 s"));
        snapshot.phase = ResultPhase::Failed(std::sync::Arc::new(QueryError::CacheIo(
            std::io::Error::other("Disk full"),
        )));
        assert!(status(&snapshot).contains("1.23 s · "));
        assert!(status(&snapshot).contains("Disk full"));
        assert!(!status(&snapshot).contains("Complete"));
        snapshot.phase = ResultPhase::Running;
        snapshot.schema = Some(std::sync::Arc::new(arrow_schema::Schema::empty()));
        assert!(!status(&snapshot).contains("1.23 s"));
    }
}
