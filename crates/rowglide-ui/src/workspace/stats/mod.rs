//! Column statistics panel: one column of the displayed tab, summarized over its
//! complete result.
//!
//! A column header's context menu opens the panel. Browse statistics cover every row
//! of the applied search and filters, and follow them when they change; SQL statistics
//! cover the last executed statement, which the backend runs again. The panel closes
//! when the tab, mode, executed statement or source schema changes. Work runs off the
//! GUI thread with its own cancellation and request identity, so it never touches the
//! Browse/SQL status or results.

mod render;

use super::{TabMode, Workspace};
use crate::i18n::query_error;
use crate::table::StatsRequested;
use arrow_schema::DataType;
use gpui_kit::*;
use rowglide_core::{BrowseQuery, Cancellation, ColumnStats, Query, QueryError};
use std::sync::Arc;

/// Statistics panel state, shared by all tabs since it describes the displayed one.
pub(super) struct StatsView {
    /// Column the open panel describes; `None` while the panel is closed.
    pub(super) target: Option<StatsTarget>,
    /// Progress or outcome of the newest request for `target`.
    pub(super) outcome: StatsOutcome,
    /// Cancels the running computation; replaced for each request.
    cancel: Cancellation,
    /// Identity of the newest request; completions of older ones change nothing.
    generation: u64,
    /// Owns the completion of the newest request.
    task: Option<Task<()>>,
    /// Panel width set by dragging its divider, retained while the panel is closed.
    pub(super) width: Pixels,
}

/// The column a statistics panel describes and the result it is computed over.
#[derive(Clone)]
pub(super) struct StatsTarget {
    /// Registry ID of the tab's source.
    pub(super) source: usize,
    /// Mode whose result the panel describes.
    pub(super) mode: TabMode,
    /// Request whose complete result is summarized, as `stats_query` builds it.
    pub(super) query: Query,
    /// Position of the column in that result's schema.
    pub(super) column: usize,
    /// Column name shown in the panel header.
    pub(super) name: SharedString,
    /// Column type from the displayed schema, shown until statistics arrive.
    pub(super) data_type: DataType,
}

/// Progress of the newest statistics request.
pub(super) enum StatsOutcome {
    /// The backend is computing; nothing to show yet.
    Loading,
    /// Statistics of the target's complete result.
    Ready(Arc<ColumnStats>),
    /// Localized failure text; the panel offers a retry.
    Failed(String),
}

impl StatsView {
    /// A closed panel `width` wide once opened.
    pub(super) fn new(width: Pixels) -> Self {
        Self {
            target: None,
            outcome: StatsOutcome::Loading,
            cancel: Cancellation::default(),
            generation: 0,
            task: None,
            width,
        }
    }

    /// Whether the panel is open.
    pub(super) fn is_open(&self) -> bool {
        self.target.is_some()
    }
}

impl Drop for StatsView {
    /// Stop a running computation when the workspace closes.
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Workspace {
    /// The request statistics of the displayed tab cover, or `None` when nothing current
    /// can be summarized (a changed or reloading source, or SQL never run).
    ///
    /// Browse uses the applied query without sort, Limit and Offset, which statistics
    /// ignore, so paging and sorting leave the request unchanged; SQL uses the last
    /// executed statement, not the editor draft.
    fn stats_query(&self) -> Option<Query> {
        let tab = self.active_tab()?;
        if tab.changed || self.reload.source == Some(tab.source.id) {
            return None;
        }
        match tab.mode {
            TabMode::Browse => Some(Query::Browse(BrowseQuery {
                sort: None,
                limit: None,
                offset: 0,
                ..tab.browse.clone()
            })),
            TabMode::Sql => tab
                .last_sql
                .clone()
                .map(|text| Query::sql(tab.source.id, text)),
        }
    }

    /// Open the panel for the header menu's column, replacing the file details and the
    /// cell inspector, and start computing.
    ///
    /// Ignores requests from an earlier table session and tabs with nothing current to
    /// summarize.
    pub(super) fn open_stats(&mut self, event: &StatsRequested, cx: &mut Context<Self>) {
        let grid = self.table.read(cx).delegate();
        if grid.view_id != event.view_id {
            return;
        }
        let Some(field) = grid
            .schema()
            .and_then(|schema| schema.fields().get(event.column).cloned())
        else {
            return;
        };
        let (Some(query), Some(tab)) = (self.stats_query(), self.active_tab()) else {
            return;
        };
        let target = StatsTarget {
            source: tab.source.id,
            mode: tab.mode,
            query,
            column: event.column,
            name: field.name().clone().into(),
            data_type: field.data_type().clone(),
        };
        self.close_file_info(cx);
        self.inspector.selected = None;
        self.inspector.pending_cell = None;
        self.stats.target = Some(target);
        self.request_stats(cx);
    }

    /// Start computing statistics for the panel's target, superseding any earlier
    /// request, which is cancelled.
    pub(super) fn request_stats(&mut self, cx: &mut Context<Self>) {
        let Some(target) = &self.stats.target else {
            return;
        };
        self.stats.cancel.cancel();
        self.stats.cancel = Cancellation::default();
        self.stats.generation += 1;
        self.stats.outcome = StatsOutcome::Loading;
        let (generation, cancel) = (self.stats.generation, self.stats.cancel.clone());
        let (query, column) = (target.query.clone(), target.column);
        let backend = self.backend.clone();
        self.stats.task = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { backend.column_stats(query, column, cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.stats.generation != generation {
                    return;
                }
                this.stats.outcome = match outcome {
                    Ok(stats) => StatsOutcome::Ready(Arc::new(stats)),
                    // Only a superseding request or closing cancels, and both moved on.
                    Err(QueryError::Cancelled) => return,
                    Err(error) => StatsOutcome::Failed(query_error(&error)),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Close the panel and cancel its computation.
    pub(super) fn close_stats(&mut self, cx: &mut Context<Self>) {
        if self.stats.target.take().is_some() {
            self.stats.cancel.cancel();
            self.stats.task = None;
            cx.notify();
        }
    }

    /// Keep the open panel consistent with the displayed tab: recompute when Browse
    /// filters or search change, close when the tab, mode, executed SQL or schema
    /// revision changes or nothing current remains. Runs after every workspace update.
    pub(super) fn sync_stats(&mut self, cx: &mut Context<Self>) {
        let Some(target) = &self.stats.target else {
            return;
        };
        let current = self
            .active_tab()
            .filter(|tab| tab.source.id == target.source && tab.mode == target.mode)
            .and_then(|_| self.stats_query());
        match (current, &target.query) {
            (Some(current), previous) if &current == previous => {}
            (Some(Query::Browse(current)), Query::Browse(previous))
                if current.schema_revision == previous.schema_revision =>
            {
                if let Some(target) = &mut self.stats.target {
                    target.query = Query::Browse(current);
                }
                self.request_stats(cx);
            }
            _ => self.close_stats(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::StatsOutcome;
    use crate::{table::StatsRequested, workspace::tests::fixture_with};
    use arrow_array::{ArrayRef, Int64Array};
    use gpui_kit::{AppContext, TestAppContext};
    use rowglide_core::{
        Backend, BatchCursor, Bin, Cancellation, ColumnStats, Histogram, MockBackend, Query,
        QueryError, Source, TopValue,
    };
    use std::sync::{Arc, Mutex};

    /// Mock sources and queries whose statistics record each request and return fixed
    /// figures.
    #[derive(Default)]
    struct Recorder {
        /// Requests in the order the backend received them.
        requests: Mutex<Vec<(Query, usize)>>,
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

        /// Record the request and return ten rows with two nulls and one top value.
        fn column_stats(
            &self,
            query: Query,
            column: usize,
            cancel: Cancellation,
        ) -> Result<ColumnStats, QueryError> {
            cancel.check()?;
            self.requests
                .lock()
                .map_err(|_| QueryError::internal("Recorder lock was poisoned"))?
                .push((query, column));
            let value: ArrayRef = Arc::new(Int64Array::from(vec![7]));
            Ok(ColumnStats {
                data_type: arrow_schema::DataType::Int64,
                rows: 10,
                nulls: 2,
                distinct: 3,
                non_finite: 0,
                range: Some((value.clone(), value.clone())),
                top: vec![TopValue { value, count: 8 }],
                histogram: Some(Histogram {
                    integers: true,
                    bins: vec![Bin {
                        start: 7.0,
                        end: 7.0,
                        count: 8,
                    }],
                }),
            })
        }
    }

    /// The header menu's request opens the panel over the applied Browse query without
    /// its page range; a stale request is ignored; changing filters recomputes; switching
    /// to SQL closes the panel.
    #[gpui_kit::test]
    fn stats_follow_the_browse_view(cx: &mut TestAppContext) {
        let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
            let recorder = Arc::new(Recorder::default());
            let (window, view) = fixture_with(cx, recorder.clone())?;
            cx.update_window(window, |_, _, cx| {
                view.update(cx, |this, cx| {
                    let view_id = this.table.read(cx).delegate().view_id;
                    this.current_mut().browse.limit = Some(5);
                    this.current_mut().browse.offset = 20;
                    this.open_stats(
                        &StatsRequested {
                            view_id: view_id.wrapping_add(1),
                            column: 1,
                        },
                        cx,
                    );
                    assert!(!this.stats.is_open());
                    this.inspector.pending_cell = Some((0, 0));
                    this.open_stats(&StatsRequested { view_id, column: 1 }, cx);
                    assert!(this.stats.is_open());
                    assert!(this.inspector.pending_cell.is_none());
                });
            })?;
            cx.run_until_parked();
            let requests = recorder
                .requests
                .lock()
                .map_err(|_| "Recorder lock was poisoned")?
                .clone();
            assert_eq!(requests.len(), 1);
            let (Query::Browse(browse), 1) = &requests[0] else {
                return Err(format!("Unexpected request {:?}", requests[0]).into());
            };
            assert_eq!((browse.limit, browse.offset, browse.sort), (None, 0, None));
            cx.update_window(window, |_, _, cx| {
                view.update(cx, |this, cx| {
                    assert!(matches!(
                        &this.stats.outcome,
                        StatsOutcome::Ready(stats) if stats.rows == 10
                    ));
                    // Paging changes nothing; a new search recomputes.
                    this.current_mut().browse.offset = 40;
                    cx.notify();
                    this.current_mut().browse.search = "Tokyo".into();
                    cx.notify();
                });
            })?;
            cx.run_until_parked();
            let requests = recorder
                .requests
                .lock()
                .map_err(|_| "Recorder lock was poisoned")?
                .clone();
            assert_eq!(requests.len(), 2);
            assert!(matches!(&requests[1].0, Query::Browse(browse) if browse.search == "Tokyo"));
            cx.update_window(window, |_, window, cx| {
                view.update(cx, |this, cx| this.switch_mode(window, cx));
            })?;
            cx.run_until_parked();
            cx.update(|cx| assert!(!view.read(cx).stats.is_open()));
            Ok(())
        })();
        assert!(outcome.is_ok(), "{outcome:?}");
    }
}
