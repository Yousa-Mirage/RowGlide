//! Table adapter for Browse pages, streamed SQL results, sorting and cell copying.

mod headers;
pub(crate) mod sizing;

use crate::i18n::{tr, tr_string};

use crate::cells;
use crate::clipboard::{
    CopyTarget, copy_menu,
    range::{CellRange, RangeCopy},
};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::SchemaRef;
use gpui_kit::component::{
    ActiveTheme,
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
    table::{Column, ColumnSort, TableDelegate, TableState},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use rowglide_core::{
    CompareOp, FilterCondition, Preview, QueryResult, ResultSnapshot, Sort, cell_filter_value,
};
use std::{collections::BTreeSet, sync::Arc};

/// Column-header event requesting a new global Browse sort.
///
/// `Some` contains the source column and direction; `None` clears sorting. The
/// workspace handles the event by querying the backend rather than rearranging
/// only the currently retained rows.
#[derive(Clone)]
pub(crate) struct SortRequested(pub(crate) Option<Sort>);

/// GPUI table delegate backed by one retained typed result.
///
/// The workspace owns query execution and publishes Browse pages or SQL progress.
/// The delegate exposes rows, columns and visible-cell summaries to the virtualized
/// table. Cache misses enqueue bounded background reads without doing file I/O here.
pub(crate) struct Grid {
    /// Row of the native cell selection, used when no pointer range takes precedence.
    pub(crate) active_cell_row: Option<usize>,
    /// Display coordinates of the current pointer selection, scoped to this result and layout.
    pub(crate) cell_range: Option<CellRange>,
    /// True between a left press on a data cell and its release.
    pub(crate) dragging_cells: bool,
    /// Visible schema indices in source order; None displays every column.
    pub(crate) visible: Option<Vec<usize>>,
    /// Selected visible fields in schema order, independent of the selected data cell.
    pub(crate) header_columns: BTreeSet<usize>,
    /// Display position of the last ordinary or toggle click, used for Shift ranges.
    pub(crate) header_anchor: Option<usize>,
    /// Changes when a different session or SQL execution takes ownership of the table.
    pub(crate) view_id: u64,
    /// Context-specific explanation for an empty successful Browse page.
    pub(crate) empty_label: SharedString,
    /// First-batch or manually adjusted widths; None until sizing completes for this session.
    pub(crate) widths: Option<Vec<Pixels>>,
    /// Active typed result, owned here rather than in the tab while displayed.
    pub(crate) preview: Option<Preview>,
    /// Active SQL cache handle; retains its disk file and provides nonblocking row access.
    pub(crate) sql_result: Option<Arc<QueryResult>>,
    /// Coalesced SQL progress snapshot used by rendering without repeated state locks.
    pub(crate) sql_snapshot: Option<ResultSnapshot>,
    /// Whether a replacement result is being loaded.
    pub(crate) loading: bool,
    /// Enables Browse header sorting; false in SQL mode.
    pub(crate) sortable: bool,
    /// Applied source-column sort used to render header indicators.
    pub(crate) sort: Option<Sort>,
    /// Event source forwarding backend sorting and captured copy requests.
    pub(crate) events: Entity<GridEvents>,
}

/// Width at actual size of a column that has not been measured or resized yet.
pub(crate) const DEFAULT_WIDTH: f32 = 150.;

/// Lightweight GPUI event entity forwarding sort and copy requests to the workspace.
///
/// Separating the event source from TableState allows the workspace to subscribe
/// to user operations without coupling the delegate to query or clipboard execution.
pub(crate) struct GridEvents;

impl EventEmitter<SortRequested> for GridEvents {}

/// Visibility change targeting schema fields in the table session that opened the menu.
pub(crate) struct ColumnVisibility {
    /// Identifies the originating view so a stale menu cannot change another tab.
    pub(crate) view_id: u64,
    /// Unique positions in the complete Arrow schema.
    pub(crate) columns: BTreeSet<usize>,
    /// True restores the column at its original position.
    pub(crate) show: bool,
}

impl EventEmitter<ColumnVisibility> for GridEvents {}

/// Condition chosen from a Browse cell's context menu for that cell's column.
///
/// The condition is in source-schema coordinates and holds an exact literal taken from
/// the cell, or a null test for a null cell. The workspace appends it to the tab's
/// filter drafts and applies them like Apply; a stale `view_id` is ignored.
pub(crate) struct FilterRequested {
    /// Table session that opened the menu; a later page or tab makes the request stale.
    pub(crate) view_id: u64,
    /// Equality or inequality with the cell's value, or a null test.
    pub(crate) condition: FilterCondition,
}

impl EventEmitter<FilterRequested> for GridEvents {}

/// Request from a column header's context menu to summarize that column.
///
/// The workspace opens the statistics panel for the column over the tab's complete
/// result; a stale `view_id` is ignored.
pub(crate) struct StatsRequested {
    /// Table session that opened the menu; a later page or tab makes the request stale.
    pub(crate) view_id: u64,
    /// Position of the column in the displayed result's schema.
    pub(crate) column: usize,
}

impl EventEmitter<StatsRequested> for GridEvents {}

impl Grid {
    /// Release both corners and ignore pointer motion until the next cell press.
    pub(crate) fn clear_cell_range(&mut self) {
        self.cell_range = None;
        self.dragging_cells = false;
    }

    /// Return the active result schema, including an empty SQL query's schema.
    pub(crate) fn schema(&self) -> Option<SchemaRef> {
        self.sql_snapshot
            .as_ref()
            .and_then(|state| state.schema.clone())
            .or_else(|| self.preview.as_ref().map(|preview| preview.schema.clone()))
    }

    /// Resolve a display position to the original Arrow field, including after columns are hidden.
    pub(crate) fn schema_index(&self, display: usize) -> Option<usize> {
        match &self.visible {
            Some(columns) => columns.get(display).copied(),
            None => (display < self.schema()?.fields().len()).then_some(display),
        }
    }

    /// Return the original position and field definition for a visible header.
    fn field(&self, display: usize) -> Option<(usize, arrow_schema::FieldRef)> {
        let index = self.schema_index(display)?;
        Some((index, self.schema()?.fields().get(index)?.clone()))
    }

    /// Width shared by the fixed row numbers and the horizontal scrollbar's left inset.
    pub(crate) fn gutter_width(&self, cx: &App) -> Pixels {
        let digits = self.rows_count(cx).max(1).ilog10() + 1;
        crate::zoom::scale(cx, 20. + 9. * digits.max(2) as f32)
    }

    /// Build a fixed-width gutter outside the horizontally scrolling data cells.
    /// Size both header and body from the retained row count, including streamed SQL rows.
    fn number_gutter(&self, label: SharedString, cx: &App) -> Div {
        div()
            .w(self.gutter_width(cx))
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_end()
            .px_2()
            .border_r_1()
            .border_color(cx.theme().table_row_border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(label)
    }

    /// Resolve a retained Browse row or request a missing SQL batch asynchronously.
    /// Returned batches share Arrow buffers; rendering never reads the disk file.
    pub(crate) fn row(&self, row: usize) -> Option<(RecordBatch, usize)> {
        if let Some(result) = &self.sql_result {
            result.row(row)
        } else {
            self.preview
                .as_ref()?
                .row(row)
                .map(|(batch, offset)| (batch.clone(), offset))
        }
    }

    /// Resolve one retained cell to its column array and batch-local row, or request a
    /// missing SQL batch asynchronously. `column` is a schema index. Only that column's
    /// `Arc` is cloned, so per-cell rendering cost does not grow with the column count.
    pub(crate) fn cell(&self, row: usize, column: usize) -> Option<(ArrayRef, usize)> {
        if let Some(result) = &self.sql_result {
            result.cell(row, column)
        } else {
            let (batch, local) = self.preview.as_ref()?.row(row)?;
            Some((batch.columns().get(column)?.clone(), local))
        }
    }

    /// Capture a full typed value, rejecting stale coordinates after a result replacement.
    pub(crate) fn copy_target(&self, row: usize, col: usize) -> Option<CopyTarget> {
        let col = self.schema_index(col)?;
        if let Some(result) = &self.sql_result {
            (row < self.sql_snapshot.as_ref()?.rows)
                .then(|| CopyTarget::Sql(result.clone(), row, col))
        } else {
            self.cell(row, col)
                .map(|(array, local)| CopyTarget::Cell(array, local))
        }
    }

    /// Build the quick filters a Browse cell offers for its own column.
    ///
    /// `column` is a schema index and `target` the cell captured by the menu. A value
    /// yields "equal to" and "not equal to" with an exact literal; a null cell yields
    /// "is null" and "is not null". Returns `None` in SQL mode (result columns have no
    /// source column), for nested or unfilterable types and for values without an exact
    /// literal, such as NaN.
    pub(crate) fn quick_filters(
        &self,
        column: usize,
        target: Option<&CopyTarget>,
    ) -> Option<QuickFilters> {
        if !self.sortable {
            return None;
        }
        let Some(CopyTarget::Cell(array, row)) = target else {
            return None;
        };
        let schema = self.schema()?;
        let field = schema.fields().get(column)?;
        let conditions = match cell_filter_value(field.data_type(), array.as_ref(), *row).ok()? {
            Some(value) => {
                [CompareOp::Equals, CompareOp::NotEquals].map(|op| FilterCondition::Compare {
                    column,
                    op,
                    value: value.clone(),
                })
            }
            None => [false, true].map(|negated| FilterCondition::IsNull { column, negated }),
        };
        Some(QuickFilters {
            view_id: self.view_id,
            conditions,
        })
    }

    /// Whether either mode retains a result, including empty or partially loaded SQL data.
    pub(crate) fn has_result(&self) -> bool {
        self.preview.is_some() || self.sql_result.is_some()
    }
}

/// The two quick filters of one Browse cell, captured when its menu opens.
pub(crate) struct QuickFilters {
    /// Table session that owned the cell.
    pub(crate) view_id: u64,
    /// Keep-this-value then exclude-this-value conditions (or null then non-null tests).
    pub(crate) conditions: [FilterCondition; 2],
}

/// Append a cell's quick filters below its copy actions.
///
/// Labels distinguish value conditions from null tests; each click emits one
/// [`FilterRequested`] holding its captured condition.
fn filter_menu(
    mut menu: PopupMenu,
    filters: QuickFilters,
    events: Entity<GridEvents>,
) -> PopupMenu {
    menu = menu.separator();
    for condition in filters.conditions {
        let label = match condition {
            FilterCondition::Compare {
                op: CompareOp::Equals,
                ..
            } => tr!("table.filter_value"),
            FilterCondition::Compare { .. } => tr!("table.exclude_value"),
            FilterCondition::IsNull { negated: false, .. } => tr!("table.filter_null"),
            FilterCondition::IsNull { negated: true, .. } => tr!("table.exclude_null"),
        };
        let events = events.clone();
        let view_id = filters.view_id;
        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
            let condition = condition.clone();
            events.update(cx, |_, cx| cx.emit(FilterRequested { view_id, condition }));
        }));
    }
    menu
}

impl TableDelegate for Grid {
    /// Return the retained result's visible column count, or zero before a result exists.
    ///
    /// An empty result with a schema still exposes its columns.
    fn columns_count(&self, _: &App) -> usize {
        self.schema().map_or(0, |schema| {
            self.visible
                .as_ref()
                .map_or(schema.fields().len(), Vec::len)
        })
    }

    /// Return the number of retained display rows, never a source or estimated total.
    fn rows_count(&self, _: &App) -> usize {
        self.sql_snapshot.as_ref().map_or_else(
            || self.preview.as_ref().map_or(0, |p| p.rows),
            |state| state.rows,
        )
    }

    /// Prefix the header with a gutter instead of inserting a synthetic schema column.
    fn render_header(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        div().id("header").child(self.number_gutter("#".into(), cx))
    }

    /// Number real rows and gently emphasize the hover tint on rows touched by the selection.
    fn render_tr(
        &mut self,
        row: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let real = row < self.rows_count(cx);
        let highlighted = real
            && (!self.header_columns.is_empty()
                || self
                    .cell_range
                    .map_or(self.active_cell_row == Some(row), |range| {
                        range.rows().contains(&row)
                    }));
        let label = if real {
            (row + 1).to_string().into()
        } else {
            SharedString::default()
        };
        div()
            .id(("row", row))
            .when(highlighted, |line| {
                line.relative().bg(cx.theme().tokens.table_hover).child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(cx.theme().foreground.opacity(0.025)),
                )
            })
            .child(self.number_gutter(label, cx))
    }

    /// Build one header from its schema name, compact type label and current sort.
    ///
    /// Nested columns and SQL results disable header sorting. An unavailable index gets
    /// a nonselectable placeholder header while results are being replaced.
    fn column(&self, index: usize, cx: &App) -> Column {
        let Some((index, field)) = self.field(index) else {
            return Column::new(format!("unavailable-{index}"), tr!("common.unavailable"))
                .selectable(false)
                .movable(false);
        };

        let mut column = Column::new(field.name().clone(), sizing::header(&field))
            .width(
                self.widths
                    .as_ref()
                    .and_then(|widths| widths.get(index))
                    .copied()
                    .unwrap_or_else(|| crate::zoom::scale(cx, DEFAULT_WIDTH)),
            )
            .min_width(crate::zoom::scale(cx, 64.))
            .paddings(crate::zoom::table_cell_padding(cx))
            .movable(false);

        // Nested values have no column-header ordering; SQL can extract a scalar.
        if self.sortable && sizing::sortable(&field) {
            column = column.sort(match self.sort.filter(|sort| sort.column == index) {
                Some(sort) if sort.descending => ColumnSort::Descending,
                Some(_) => ColumnSort::Ascending,
                None => ColumnSort::Default,
            });
        }

        column
    }

    /// Attach the native-style context menu to the name and type shown in the header.
    fn render_th(
        &mut self,
        index: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        self.header_menu(index, cx)
    }

    /// Translate GPUI's column sort state into an engine-independent sort event.
    ///
    /// Ignores requests when sorting is disabled. The workspace applies the event to
    /// the full source query and reloads a page; this delegate does not reorder batches.
    fn perform_sort(
        &mut self,
        column: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if !self.sortable {
            return;
        }
        let Some(column) = self.schema_index(column) else {
            return;
        };
        let sort = match sort {
            ColumnSort::Ascending => Some(Sort {
                column,
                descending: false,
            }),
            ColumnSort::Descending => Some(Sort {
                column,
                descending: true,
            }),
            _ => None,
        };

        // Delegate sorting to the backend so it covers the full result.
        self.events.update(cx, |_, cx| cx.emit(SortRequested(sort)));
    }

    /// Expose whether the workspace is currently replacing this table's result.
    fn loading(&self, _: &App) -> bool {
        self.loading
    }

    /// Render one visible cell using a compact Arrow summary and ellipsis overflow.
    ///
    /// `row` is relative to the retained page/result and `col` is a visible column index
    /// supplied by TableState. Missing SQL rows show a loading label; null values (not
    /// text reading `null`) use the muted color. Each menu retains its original typed
    /// target. Rendering performs no synchronous backend or disk access.
    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(source) = self.schema_index(col) else {
            return div().into_any_element();
        };
        let cell = self.cell(row, source);
        // Only a real null is muted; text that reads "null" is ordinary data.
        let null = cell
            .as_ref()
            .is_some_and(|(array, local)| cells::is_null(array.as_ref(), *local));
        let value = cell
            .map(|(array, local)| cells::summary(&array, local))
            .unwrap_or_else(|| {
                if self.sql_result.is_some() {
                    tr_string!("common.loading")
                } else {
                    String::new()
                }
            });
        let color = if null {
            cx.theme().muted_foreground
        } else {
            cx.theme().foreground
        };

        let target = self.copy_target(row, col);
        let events = self.events.clone();
        let table = cx.weak_entity();
        let selected = self
            .cell_range
            .is_some_and(|range| range.anchor != (row, col) && range.includes(row, col));

        // Fill the positioned table cell, including its padding; inset only the text.
        let padding = crate::zoom::table_cell_padding(cx);
        div()
            .id(SharedString::from(format!("cell-{row}-{col}")))
            .absolute()
            .inset_0()
            .pl(padding.left)
            .pr(padding.right)
            .pt(padding.top)
            .pb(padding.bottom)
            .text_sm()
            .when(selected || self.header_columns.contains(&source), |cell| {
                cell.bg(cx.theme().tokens.table_active)
            })
            .text_color(color)
            .overflow_hidden()
            .text_ellipsis()
            .child(value)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseDownEvent, window, cx| {
                    let point = (row, col);
                    let anchor = if event.modifiers.shift {
                        table
                            .delegate()
                            .cell_range
                            .map(|r| r.anchor)
                            .or_else(|| table.selected_cell())
                            .unwrap_or(point)
                    } else {
                        point
                    };
                    if table.selected_cell() != Some(anchor) {
                        table.set_selected_cell(anchor.0, anchor.1, cx);
                    }
                    let grid = table.delegate_mut();
                    grid.clear_headers();
                    grid.cell_range = Some(CellRange { anchor, end: point });
                    grid.dragging_cells = true;
                    table.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |table, _, _, cx| {
                    if table
                        .delegate()
                        .cell_range
                        .is_some_and(|r| !r.includes(row, col))
                    {
                        table.delegate_mut().clear_cell_range();
                        cx.notify();
                    }
                }),
            )
            // The parent normally selects the clicked cell on release. An extension moves
            // only the range endpoint; ordinary clicks still use its double-click handling.
            .on_click(cx.listener(|table, click: &ClickEvent, _, cx| {
                if click.modifiers().shift
                    || table
                        .delegate()
                        .cell_range
                        .is_some_and(|range| range.anchor != range.end)
                {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_move(cx.listener(move |table, event: &MouseMoveEvent, _, cx| {
                let grid = table.delegate_mut();
                if grid.dragging_cells
                    && event.pressed_button == Some(MouseButton::Left)
                    && let Some(range) = &mut grid.cell_range
                    && range.end != (row, col)
                {
                    range.end = (row, col);
                    cx.notify();
                }
            }))
            .context_menu(move |menu, _, cx| {
                let rectangle = table.upgrade().and_then(|table| {
                    let grid = table.read(cx).delegate();
                    if !grid.header_columns.contains(&source)
                        && !grid.cell_range.is_some_and(|r| r.includes(row, col))
                    {
                        return None;
                    }
                    RangeCopy::capture(grid, cx)
                });
                if let Some(range) = rectangle {
                    crate::clipboard::range_menu(menu, range, events.clone())
                } else {
                    let menu = copy_menu(menu, target.clone(), events.clone());
                    let filters = table.upgrade().and_then(|table| {
                        let grid = table.read(cx).delegate();
                        grid.quick_filters(source, target.as_ref())
                    });
                    match filters {
                        Some(filters) => filter_menu(menu, filters, events.clone()),
                        None => menu,
                    }
                }
            })
            .into_any_element()
    }

    /// Return the same compact summary used by the visible cell as a shared label.
    ///
    /// Returns `None` when the result or row is unavailable. The column index is supplied
    /// by TableState and must be within the result schema. Text can be truncated by
    /// `cells::summary`; this is not a full-value serialization.
    fn cell_label(&self, row: usize, col: usize, _: &App) -> Option<SharedString> {
        let col = self.schema_index(col)?;
        self.cell(row, col)
            .map(|(array, local)| cells::summary(&array, local).into())
    }

    /// Render the centered empty-state hint for Browse or SQL mode.
    ///
    /// Browse uses the successful applied page's predicate/range context. Before a
    /// result exists it prompts for execution; SQL has its own empty-result label.
    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child(if self.sortable && !self.has_result() {
                tr!("table.no_result")
            } else if self.sortable {
                self.empty_label.clone()
            } else {
                tr!("table.empty_sql")
            })
    }
}
