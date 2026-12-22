//! Per-file browse and SQL sessions with bounded result retention.

use super::Status;
use crate::i18n::tr_string;

use arrow_array::ArrayRef;
use rowglide_core::{
    BrowsePage, BrowseQuery, Cancellation, FilterError, FilterGroup, Preview, Query, QueryError,
    QueryResult, Source,
};
use std::{collections::HashSet, sync::Arc};

/// Select which independent query and result session a file tab exposes.
///
/// Browse uses source filtering/sorting and explicit pages; SQL uses the editor's
/// last executed statement and its own result schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabMode {
    /// Structured source filtering, sorting and explicit page navigation.
    Browse,
    /// User-authored query draft, last execution and independent result schema.
    Sql,
}

impl TabMode {
    /// The other mode of the same tab.
    pub(super) fn other(self) -> Self {
        match self {
            Self::Browse => Self::Sql,
            Self::Sql => Self::Browse,
        }
    }
}

/// Identity of the only background request allowed to update the active view.
///
/// Generation changes invalidate replaced/cancelled requests. Stable source IDs and
/// mode prevent cross-session writes even when closing a tab shifts other indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RequestKey {
    /// Monotonic workspace request revision, also advanced on cancellation/restoration.
    pub(super) generation: u64,
    /// Backend source ID at submission, independent of the tab position.
    pub(super) source: usize,
    /// Browse or SQL session that submitted this request.
    pub(super) mode: TabMode,
}

/// One editable predicate row; incomplete literal text is retained until Apply.
#[derive(Clone, PartialEq)]
pub(super) struct FilterDraft {
    /// Stable editor identity; never derived from the row's current list position.
    pub(super) id: usize,
    /// Whether this row is an alternative (OR) to the row above instead of starting a new
    /// group; false on the first row.
    pub(super) or: bool,
    /// Index into the source schema, never into the visible SQL schema.
    pub(super) column: usize,
    /// Decoded source data type captured when the column is selected.
    pub(super) data_type: arrow_schema::DataType,
    /// A comparison, or None for an explicit null test.
    pub(super) op: Option<rowglide_core::CompareOp>,
    /// With no comparison, selects IS NOT NULL rather than IS NULL.
    pub(super) negated: bool,
    /// Editable literal; null tests ignore it and text comparison preserves whitespace.
    pub(super) value: String,
}

impl FilterDraft {
    /// Parse one raw row without mutating controls; backend validation checks the schema again.
    pub(super) fn condition(&self) -> Result<rowglide_core::FilterCondition, FilterError> {
        Ok(if let Some(op) = self.op {
            rowglide_core::FilterCondition::Compare {
                column: self.column,
                op,
                value: rowglide_core::parse_filter_value(&self.data_type, &self.value)?,
            }
        } else {
            rowglide_core::FilterCondition::IsNull {
                column: self.column,
                negated: self.negated,
            }
        })
    }
}

/// Editable Browse text kept independently from the last applied query.
///
/// Values may be incomplete or invalid. Parsing occurs on Apply/navigation checks;
/// switching tabs preserves the original strings rather than silently correcting them.
#[derive(Clone, PartialEq)]
pub(super) struct BrowseDraft {
    /// Raw editable conditions, independent of the last successfully applied query.
    pub(super) filters: Vec<FilterDraft>,
    /// Unapplied filter text, preserved exactly while editing.
    pub(super) search: String,
    /// Editable page-size text, including blanks or invalid drafts.
    pub(super) limit: String,
    /// Editable zero-based start text, including blanks or invalid drafts.
    pub(super) offset: String,
}

impl Default for BrowseDraft {
    /// Initialize empty search text, the default 1,000-row page size and offset zero.
    fn default() -> Self {
        Self {
            filters: Vec::new(),
            search: String::new(),
            limit: BrowsePage::default().limit().to_string(),
            offset: "0".into(),
        }
    }
}

impl BrowseDraft {
    /// Parse the rows into groups, starting one at every row that is not an alternative.
    ///
    /// # Errors
    ///
    /// Returns the first row that cannot be parsed, with its one-based position.
    pub(super) fn filter_groups(&self) -> Result<Vec<FilterGroup>, FilterError> {
        let mut groups: Vec<FilterGroup> = Vec::new();
        for (index, row) in self.filters.iter().enumerate() {
            let condition = row.condition().map_err(|source| FilterError::Condition {
                index: index + 1,
                source: Box::new(source),
            })?;
            let group = match groups.pop_if(|_| row.or) {
                Some(group) => group.or(condition),
                None => condition.into(),
            };
            groups.push(group);
        }
        Ok(groups)
    }

    /// Parse range drafts into a validated positive-limit Browse page.
    ///
    /// Whitespace is ignored; blank Limit/Offset resolve to 1,000/0. Returns errors for
    /// invalid integers, zero page sizes or ranges exceeding the lookahead-safe bound.
    /// The original draft strings are not modified.
    pub(super) fn page(&self) -> Result<BrowsePage, QueryError> {
        let parse = |text: &str, default: usize| {
            if text.trim().is_empty() {
                Ok(default)
            } else {
                text.trim()
                    .parse::<usize>()
                    .map_err(|_| QueryError::from(rowglide_core::RequestError::InvalidRange))
            }
        };
        BrowsePage::new(
            parse(&self.limit, BrowsePage::default().limit())?,
            parse(&self.offset, 0)?,
        )
    }

    /// Check whether the current text describes the applied Browse query.
    ///
    /// Search text must match exactly; range text is compared by parsed numeric value.
    /// Invalid ranges or pending changes return false and disable page navigation.
    pub(super) fn matches_query(&self, query: &BrowseQuery) -> bool {
        self.search.trim() == query.search
            && self
                .filter_groups()
                .is_ok_and(|filters| filters == query.filters)
            && self.page().is_ok_and(|page| {
                Some(page.limit()) == query.limit && page.offset() == query.offset
            })
    }
}

/// Completed Browse page metadata kept separately from the active table buffers.
///
/// Stores the requested range, actual displayed row count and one-row lookahead
/// result. It belongs to one tab's Browse result and is cleared on replacement or
/// eviction so navigation cannot reuse stale next-page information.
#[derive(Clone, Copy)]
pub(super) struct PageSummary {
    /// Validated page requested by the completed Browse operation.
    pub(super) range: BrowsePage,
    /// Actual retained rows, at most the requested page size.
    pub(super) rows: usize,
    /// Whether lookahead fetched a row beyond the displayed page.
    pub(super) has_next: bool,
}

impl PageSummary {
    /// Format a one-based displayed row range without claiming a total result count.
    ///
    /// Empty pages report zero rows and their requested offset. Nonempty pages show
    /// End of results only when lookahead found no further row.
    pub(super) fn label(self, locale: &str) -> String {
        if self.rows == 0 {
            tr_string!(
                "browse.empty",
                locale = locale,
                offset = self.range.offset()
            )
        } else {
            tr_string!(
                "browse.range",
                locale = locale,
                start = self.range.offset() + 1,
                end = self.range.offset() + self.rows,
                rows = self.rows,
                ending = if self.has_next {
                    String::new()
                } else {
                    tr_string!("browse.end", locale = locale)
                }
            )
        }
    }
}

/// Persistent queries, drafts and result snapshots for one registered file.
///
/// Browse and SQL own separate applied state. Inactive results live here; the
/// active result's Arrow buffers move into the shared table. Page metadata remains
/// with the tab. Drafts survive cancellation, mode switches and cache eviction.
pub(super) struct TabState {
    /// Registered file metadata shared by both modes.
    pub(super) source: Source,
    /// Latched external change: retained data may be stale and new reads require reload.
    pub(super) changed: bool,
    /// File information preferences, independent of Browse/SQL query state.
    pub(super) info: super::file_info::InfoPreferences,
    /// Last applied Browse query, independent of pending input text.
    pub(super) browse: BrowseQuery,
    /// Saved SQL editor draft; execution uses last_sql instead.
    pub(super) sql: String,
    /// Session currently exposed when this file tab is active.
    pub(super) mode: TabMode,
    /// Saved Browse control strings, including unapplied changes.
    pub(super) drafts: BrowseDraft,
    /// Whether this tab exposes its filter editor in Browse mode.
    pub(super) filters_open: bool,
    /// Most recently submitted SQL text, or None before the first execution.
    pub(super) last_sql: Option<String>,
    /// Browse-only page metadata, retained buffers and inspector state.
    pub(super) browse_result: ResultState,
    /// SQL-only result buffers and inspector state.
    pub(super) sql_result: ResultState,
    /// Whether the displayed SQL failure already started a CSV/TSV repair (text
    /// fallback, encoding detection or row padding); reset when a statement runs, so
    /// restoring the
    /// failed result does not retry it.
    pub(super) sql_fallback_tried: bool,
}

impl TabState {
    /// Create an uninitialized Browse tab for a registered source.
    ///
    /// Starts at the default first page and seeds the SQL editor with a 100-row example.
    /// Neither Browse nor SQL executes until the workspace activates/runs the session.
    pub(super) fn new(source: Source) -> Self {
        Self {
            browse: BrowseQuery {
                source: source.id,
                schema_revision: source.schema_revision,
                limit: Some(BrowsePage::default().limit()),
                ..BrowseQuery::default()
            },
            source,
            changed: false,
            info: super::file_info::InfoPreferences::default(),
            sql: "SELECT * FROM current_file LIMIT 100;".into(),
            mode: TabMode::Browse,
            drafts: BrowseDraft::default(),
            filters_open: false,
            last_sql: None,
            browse_result: ResultState::default(),
            sql_result: ResultState::default(),
            sql_fallback_tried: false,
        }
    }

    /// Borrow the saved result state of `mode`, whether or not it is displayed.
    pub(super) fn result(&self, mode: TabMode) -> &ResultState {
        match mode {
            TabMode::Browse => &self.browse_result,
            TabMode::Sql => &self.sql_result,
        }
    }

    /// Cancel `mode`'s request, invalidating late completions with `stamp`.
    ///
    /// A SQL result retained in this tab stops generating; retained pages and rows stay
    /// available. A displayed SQL result lives in the shared table instead and is
    /// cancelled through `Workspace::cancel`.
    pub(super) fn stop_mode(&mut self, mode: TabMode, stamp: u64) {
        let state = match mode {
            TabMode::Browse => &mut self.browse_result,
            TabMode::Sql => &mut self.sql_result,
        };
        state.request.stop(stamp);
        if let Some(result) = &state.sql_result {
            result.cancel();
        }
    }

    /// Borrow the saved result state corresponding to this tab's active mode.
    pub(super) fn result_mut(&mut self) -> &mut ResultState {
        match self.mode {
            TabMode::Browse => &mut self.browse_result,
            TabMode::Sql => &mut self.sql_result,
        }
    }

    /// Determine whether `next` (Next) or its opposite (Previous) is currently usable.
    ///
    /// Requires Browse mode, no in-flight query and drafts matching the applied query.
    /// Next needs completed lookahead evidence; Previous only needs a positive applied
    /// offset, allowing recovery from empty or failed pages.
    pub(super) fn can_turn_page(&self, next: bool, busy: bool, draft: &BrowseDraft) -> bool {
        if self.changed
            || self.mode != TabMode::Browse
            || busy
            || !draft.matches_query(&self.browse)
        {
            return false;
        }
        if next {
            self.browse_result.page.is_some_and(|page| page.has_next)
        } else {
            self.browse.offset > 0
        }
    }

    /// Rebuild the request for the last executed SQL statement of this tab.
    ///
    /// SQL drafts are excluded until Run is pressed. Returns `None` before any SQL
    /// execution, so callers cannot run a placeholder session by accident.
    pub(super) fn sql_query(&self) -> Option<Query> {
        self.last_sql
            .as_ref()
            .map(|text| Query::sql(self.source.id, text.clone()))
    }
}

/// The newest background request of one tab mode, owned by that tab rather than the view.
///
/// Requests keep running while their tab or mode is hidden; completions are matched by
/// `generation` and stored into the owning tab. Dropping the request (closing or
/// reloading its tab) cancels its background work.
#[derive(Default)]
pub(super) struct Request {
    /// Workspace-unique identity of the newest request; other completions are stale.
    pub(super) generation: u64,
    /// Cooperative cancellation for the newest request's background work.
    pub(super) cancel: Cancellation,
    /// Browse completion or SQL observer; dropping it stops UI updates only.
    pub(super) task: Option<gpui_kit::Task<()>>,
    /// Whether the newest Browse page or SQL result is still being produced.
    pub(super) busy: bool,
}

impl Request {
    /// Cancel any previous work and start tracking a new request with `generation`.
    /// Returns the new request's cancellation token for its background work.
    pub(super) fn restart(&mut self, generation: u64) -> Cancellation {
        self.cancel.cancel();
        self.task = None;
        self.cancel = Cancellation::default();
        self.generation = generation;
        self.busy = true;
        self.cancel.clone()
    }

    /// Cancel the request, invalidate late completions with `generation` and clear busy.
    pub(super) fn stop(&mut self, generation: u64) {
        self.cancel.cancel();
        self.task = None;
        self.generation = generation;
        self.busy = false;
    }
}

impl Drop for Request {
    /// Signal cancellation so closed or replaced tabs release their background work.
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// One mode's retained result, inspector state, status and cache bookkeeping.
///
/// `preview` and `sql_result` move into the active table while displayed and are
/// absent after eviction or before a result exists. `initialized` distinguishes a never-run session
/// from one requiring explicit reload. Page metadata is meaningful only for Browse.
pub(super) struct ResultState {
    /// Visible schema indices retained while this session is inactive; None shows every field.
    pub(super) visible: Option<Vec<usize>>,
    /// Initial or manually resized column widths, retained across view switches and eviction.
    pub(super) widths: Option<Vec<gpui_kit::Pixels>>,
    /// Inactive result buffers; moved into the shared table while active.
    pub(super) preview: Option<Preview>,
    /// Retained SQL result and temporary file, independently owned from the Browse page.
    pub(super) sql_result: Option<Arc<QueryResult>>,
    /// Completed Browse navigation metadata; absent for SQL and invalidated pages.
    pub(super) page: Option<PageSummary>,
    /// Saved status message data restored with this session and translated when rendered.
    pub(super) status: Status,
    /// Whether the saved status is displayed as an error.
    pub(super) error: bool,
    /// Inspector column label, shared Arrow array and row within that array.
    pub(super) selected: Option<(String, ArrayRef, usize)>,
    /// Inspector node paths currently expanded in this session.
    pub(super) expanded: HashSet<String>,
    /// Workspace generation at last save, used to choose cached-result eviction.
    pub(super) touched: u64,
    /// Whether a request has been started; prevents automatic reload after eviction.
    pub(super) initialized: bool,
    /// Newest background request for this mode, kept across tab and mode switches.
    pub(super) request: Request,
}

impl ResultState {
    /// Whether this mode is still producing rows.
    ///
    /// A retained SQL result reports its own phase, because its observer (which updates
    /// the busy flag) is dropped while the tab is hidden; Browse uses the request flag.
    pub(super) fn running(&self) -> bool {
        match &self.sql_result {
            Some(result) => result.snapshot().phase == rowglide_core::ResultPhase::Running,
            None => self.request.busy,
        }
    }
}

impl Default for ResultState {
    /// Initialize an unqueried result session with Ready status and no retained data.
    fn default() -> Self {
        Self {
            widths: None,
            visible: None,
            preview: None,
            sql_result: None,
            page: None,
            status: Status::Message("common.ready"),
            error: false,
            selected: None,
            expanded: HashSet::new(),
            touched: 0,
            initialized: false,
            request: Request::default(),
        }
    }
}

/// Remove a valid tab and drop its saved sessions while preserving the active source.
/// Closing the active tab selects its right neighbor, or the leftmost available
/// predecessor at the end. An empty workspace uses index zero; stale indices do nothing.
pub(super) fn remove_tab(tabs: &mut Vec<TabState>, active: &mut usize, index: usize) {
    if index >= tabs.len() {
        return;
    }
    tabs.remove(index);
    if index < *active {
        *active -= 1;
    } else if index == *active {
        *active = index.min(tabs.len().saturating_sub(1));
    }
}

/// Evict the least recently touched stored results until at most three remain.
///
/// The active result normally lives in the table and is not counted here. Eviction
/// releases Browse buffers, SQL file handles, inspector references and page metadata, keeping
/// drafts and applied queries for explicit reload. This bounds retained entries,
/// not all engine/transient allocations in the process.
pub(super) fn trim_cache(tabs: &mut [TabState]) {
    loop {
        let mut entries = tabs
            .iter()
            .enumerate()
            .flat_map(|(index, tab)| {
                [
                    (TabMode::Browse, &tab.browse_result),
                    (TabMode::Sql, &tab.sql_result),
                ]
                .into_iter()
                .filter(|(_, result)| result.preview.is_some() || result.sql_result.is_some())
                // Never evict work still running in a hidden tab; the shared result store
                // bounds SQL memory and disk regardless.
                .filter(|(_, result)| !result.running())
                .map(move |(mode, result)| (result.touched, index, mode))
            })
            .collect::<Vec<_>>();
        if entries.len() <= 3 {
            break;
        }
        entries.sort_by_key(|entry| entry.0);
        let (_, index, mode) = entries[0];
        let tab = &mut tabs[index];
        let result = match mode {
            TabMode::Browse => &mut tab.browse_result,
            TabMode::Sql => &mut tab.sql_result,
        };
        result.preview = None;
        result.sql_result = None;
        result.page = None;
        result.selected = None;
        result.expanded.clear();
        result.status = Status::Message("query.released");
        result.error = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{Int64Array, RecordBatch};
    use arrow_schema::{DataType, Field, Schema};
    use rowglide_core::Sort;
    use std::sync::Arc;

    /// Construct a minimal one-row source tab for pure state tests without GPUI setup.
    fn tab(id: usize) -> TabState {
        TabState::new(Source {
            schema: Arc::new(Schema::empty()),
            schema_revision: 0,
            id,
            name: format!("{id}.parquet"),
            path: None,
            format: rowglide_core::SourceFormat::Parquet,
            rows: Some(1),
            parquet: None,
            dataset: None,
            text_columns: Vec::new(),
            encoding: None,
            null_padding: false,
            extra_columns: 0,
            widest_row_scanned: false,
            long_lines: false,
            whole_types: false,
        })
    }

    /// Closing neighbors preserves the active source; closing it selects right, then left.
    /// The final removal releases saved Arrow data and leaves a reusable empty workspace.
    #[test]
    fn closing_tabs_preserves_identity_and_releases_data() {
        let mut tabs = vec![tab(10), tab(20), tab(30), tab(40)];
        let mut active = 1;
        let key = RequestKey {
            generation: 7,
            source: tabs[active].source.id,
            mode: TabMode::Browse,
        };
        remove_tab(&mut tabs, &mut active, 3);
        assert_eq!(active, 1);
        remove_tab(&mut tabs, &mut active, 0);
        assert_eq!(active, 0);
        assert_eq!(tabs[active].source.id, key.source);
        tabs[active].sql = "unfinished SQL".into();
        remove_tab(&mut tabs, &mut active, 99);
        assert_eq!(tabs[active].sql, "unfinished SQL");

        remove_tab(&mut tabs, &mut active, 0);
        assert_eq!(tabs[active].source.id, 30);
        tabs.push(tab(50));
        active = 1;
        remove_tab(&mut tabs, &mut active, 1);
        assert_eq!(tabs[active].source.id, 30);
        let array: ArrayRef = Arc::new(Int64Array::from(vec![1]));
        let retained = Arc::downgrade(&array);
        tabs[0].browse_result.selected = Some(("id".into(), array, 0));
        remove_tab(&mut tabs, &mut active, 0);
        assert!(tabs.is_empty());
        assert_eq!(active, 0);
        assert!(retained.upgrade().is_none());
        remove_tab(&mut tabs, &mut active, 0);
        tabs.push(tab(60));
        assert_eq!(tabs[active].source.id, 60);
    }

    /// Verify that changing any request identity component makes a result stale.
    #[test]
    fn request_identity_rejects_other_tabs_modes_and_generations() {
        let current = RequestKey {
            generation: 7,
            source: 2,
            mode: TabMode::Browse,
        };
        assert_ne!(
            current,
            RequestKey {
                generation: 6,
                ..current
            }
        );
        assert_ne!(
            current,
            RequestKey {
                source: 1,
                ..current
            }
        );
        assert_ne!(
            current,
            RequestKey {
                mode: TabMode::Sql,
                ..current
            }
        );
    }

    /// Check default/blank range parsing, invalid values and detection of unapplied edits.
    #[test]
    fn drafts_validate_page_sizes_and_require_apply() -> Result<(), QueryError> {
        let mut draft = BrowseDraft::default();
        let query = tab(0).browse;
        assert!(draft.matches_query(&query));
        draft.limit.clear();
        draft.offset.clear();
        assert_eq!(draft.page()?, BrowsePage::default());
        for invalid in ["0", "-1", "1.5", "abc", "18446744073709551616"] {
            draft.limit = invalid.into();
            assert!(draft.page().is_err());
            assert!(!draft.matches_query(&query));
        }
        draft.limit = " 10000 ".into();
        draft.offset = " 500 ".into();
        assert_eq!(draft.page()?, BrowsePage::new(10000, 500)?);
        assert!(!draft.matches_query(&query));
        draft.offset = "-1".into();
        assert!(draft.page().is_err());
        Ok(())
    }

    /// Exercise navigation eligibility through loading, pending edits, EOF and SQL switches.
    ///
    /// Also checks the displayed final-page range and isolation from a newly opened tab.
    #[test]
    fn navigation_obeys_completed_pages_pending_edits_and_mode() -> Result<(), QueryError> {
        let mut first = tab(0);
        let mut draft = BrowseDraft::default();
        assert!(!first.can_turn_page(false, false, &draft));
        assert!(!first.can_turn_page(true, false, &draft));
        first.browse_result.page = Some(PageSummary {
            range: BrowsePage::default(),
            rows: 1000,
            has_next: true,
        });
        assert!(first.can_turn_page(true, false, &draft));
        assert!(!first.can_turn_page(true, true, &draft));
        draft.search = "pending".into();
        assert!(!first.can_turn_page(true, false, &draft));
        draft.search.clear();

        first.browse.offset = 1000;
        draft.offset = "1000".into();
        first.browse_result.page = Some(PageSummary {
            range: BrowsePage::new(1000, 1000)?,
            rows: 50,
            has_next: false,
        });
        assert!(first.can_turn_page(false, false, &draft));
        assert!(!first.can_turn_page(true, false, &draft));
        first.mode = TabMode::Sql;
        assert!(!first.can_turn_page(false, false, &draft));
        first.mode = TabMode::Browse;
        assert!(first.can_turn_page(false, false, &draft));
        assert_eq!(
            first
                .browse_result
                .page
                .map(|page| page.label("en"))
                .as_deref(),
            Some("Rows 1001–1050 · 50 rows · End of results")
        );
        assert!(tab(1).browse_result.page.is_none());
        Ok(())
    }

    /// Verify that SQL excludes Browse parameters while each mode keeps its own drafts.
    ///
    /// Switching back restores the applied Browse query, including sort and range,
    /// without applying invalid text or altering another file's session.
    #[test]
    fn modes_keep_applied_queries_and_drafts_separate() {
        let mut first = tab(4);
        first.browse.search = "London".into();
        first.browse.limit = Some(8);
        first.browse.offset = 2;
        first.browse.sort = Some(Sort {
            column: 0,
            descending: true,
        });
        first.drafts.limit = "invalid draft".into();
        first.sql = "unfinished SQL".into();
        first.last_sql = Some("SELECT * FROM current_file LIMIT 100;".into());
        first.mode = TabMode::Sql;
        assert_eq!(
            first.sql_query(),
            Some(Query::sql(4, "SELECT * FROM current_file LIMIT 100;"))
        );
        first.mode = TabMode::Browse;
        assert_eq!(first.browse.search, "London");
        assert_eq!(first.browse.limit, Some(8));
        assert_eq!(first.drafts.limit, "invalid draft");
        assert_eq!(first.sql, "unfinished SQL");
        let other = tab(9);
        assert!(other.browse.search.is_empty());
        assert_eq!(other.sql_query(), None);
        assert_eq!(other.mode, TabMode::Browse);
    }

    /// Verify that cache eviction releases both table and inspector Arrow references.
    ///
    /// Weak references detect retained-buffer leaks; assertions also ensure page
    /// metadata is cleared and editable SQL drafts survive eviction.
    #[test]
    fn eviction_releases_inspector_arrays_but_keeps_inputs()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut tabs = vec![tab(0), tab(1), tab(2), tab(3)];
        let values = Arc::new(Int64Array::from(vec![1]));
        let weak = Arc::downgrade(&values);
        let schema = Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, false)]));
        for (index, tab) in tabs.iter_mut().enumerate() {
            tab.sql = format!("draft {index}");
            tab.browse_result.touched = index as u64;
            tab.browse_result.widths = Some(vec![gpui_kit::px(180.)]);
            tab.browse_result.page = Some(PageSummary {
                range: BrowsePage::default(),
                rows: 1,
                has_next: false,
            });
            let array: ArrayRef = if index == 0 {
                values.clone()
            } else {
                Arc::new(Int64Array::from(vec![2]))
            };
            tab.browse_result.selected = Some(("id".into(), array.clone(), 0));
            tab.browse_result.preview = Some(Preview {
                schema: schema.clone(),
                batches: vec![RecordBatch::try_new(schema.clone(), vec![array])?],
                rows: 1,
                total_rows: Some(1),
                truncated: false,
            });
        }
        drop(values);
        trim_cache(&mut tabs);
        assert!(tabs[0].browse_result.preview.is_none());
        assert!(tabs[0].browse_result.page.is_none());
        assert!(tabs[0].browse_result.selected.is_none());
        assert!(weak.upgrade().is_none());
        assert_eq!(tabs[0].sql, "draft 0");
        assert_eq!(tabs[0].browse_result.widths, Some(vec![gpui_kit::px(180.)]));
        assert!(
            tabs[1..]
                .iter()
                .all(|tab| tab.browse_result.preview.is_some())
        );
        Ok(())
    }

    /// SQL handles participate in the same eviction budget while drafts remain per tab.
    #[test]
    fn eviction_releases_sql_results() -> Result<(), QueryError> {
        let mut tabs = vec![tab(0), tab(1), tab(2), tab(3)];
        let mut handles = Vec::new();
        for (index, tab) in tabs.iter_mut().enumerate() {
            let result = Arc::new(QueryResult::start(
                rowglide_core::ResultStore::new(rowglide_core::CacheLimits::default())?,
                Arc::new(rowglide_core::MockBackend),
                Query::default(),
                Cancellation::default(),
                rowglide_core::ResultLimits::default(),
            )?);
            result.cancel();
            handles.push(Arc::downgrade(&result));
            tab.sql = format!("draft {index}");
            tab.sql_result.touched = index as u64;
            tab.sql_result.sql_result = Some(result);
        }
        trim_cache(&mut tabs);
        assert!(handles[0].upgrade().is_none());
        assert!(handles[1..].iter().all(|handle| handle.upgrade().is_some()));
        assert_eq!(tabs[0].sql, "draft 0");
        Ok(())
    }
}
