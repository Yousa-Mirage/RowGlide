//! Workspace state, event wiring, and top-level layout.

mod actions;
mod clipboard;
mod columns;
mod controls;
mod export;
mod file_info;
mod files;
mod filters;
mod freshness;
mod inspector;
mod memory;
mod query;
mod sizing;
mod sql;
mod state;
mod stats;
mod status;

use status::Status;
#[cfg(test)]
mod tests;
mod welcome;

use crate::i18n::tr;
use crate::theme;

use state::{TabMode, TabState};

use crate::table::{Grid, GridEvents, SortRequested};
use gpui_kit::base::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{
    ActiveTheme, Sizable,
    input::{EditorState, InputState},
    table::{DataTable, TableEvent, TableState},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use rowglide_core::{Backend, BrowsePage, BrowseQuery, Cancellation};
use std::{path::PathBuf, sync::Arc};

/// Identifies which right-side panel a divider drag resizes.
#[derive(Clone)]
enum ResizePanel {
    /// Selected-cell preview, with its own remembered width.
    Inspector,
    /// Parquet metadata, independent of the cell preview width.
    FileInfo,
    /// Column statistics, with their own remembered width.
    Stats,
}

impl Render for ResizePanel {
    /// The divider provides drag feedback without a floating preview.
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Drag payload of the divider under the SQL editor, which resizes the editor's height.
#[derive(Clone)]
struct ResizeSql;

impl Render for ResizeSql {
    /// The divider provides drag feedback without a floating preview.
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Owns the active GUI controls and coordinates independent per-file sessions.
///
/// Tabs retain Browse/SQL queries, drafts and inactive results; the table owns the
/// active result. Background tasks use the injected Backend and request identities
/// so cancelled or superseded work cannot overwrite the visible session.
pub(crate) struct Workspace {
    // Dataset and active query.
    /// Shared engine-independent backend injected by the application entry point.
    backend: Arc<dyn Backend>,
    /// One SQL result budget shared by all open tabs.
    results: Arc<rowglide_core::ResultStore>,
    /// Open file sessions in Folder Tabs order.
    tabs: Vec<TabState>,
    /// Recent-file history shown on the welcome page and in the File menu.
    recent: welcome::RecentHistory,
    /// Index of the selected session; read through the fallible `active_tab()` accessors.
    active_tab: usize,
    /// Browse request candidate; the tab retains the last successfully applied Browse query.
    query: BrowseQuery,

    // Persistent GPUI controls and subscriptions.
    /// Menu bar beneath the native title bar on platforms without a system menu bar.
    menu_bar: Option<Entity<component::menu::AppMenuBar>>,
    /// Shared virtualized table entity holding the active result buffers.
    table: Entity<TableState<Grid>>,
    /// Stable focus target for opening files, including the empty workspace.
    open_focus: FocusHandle,
    /// Tracked by the file-tab wrapper, so it contains focus whenever a file tab (each
    /// focused by gpui-kit's own handle) or the wrapper itself is focused. Not a tab stop.
    tabs_focus: FocusHandle,
    /// Horizontal file-tab scroll position, used to reveal keyboard selections.
    tabs_scroll: ScrollHandle,
    /// Horizontal metadata-tab scroll position for narrow detail panels.
    info_tabs_scroll: ScrollHandle,
    /// Tracked by the metadata section tab wrapper; contains focus while a section tab is
    /// focused. Not a tab stop.
    info_tabs_focus: FocusHandle,
    /// Editable Browse text filter control.
    search: Entity<InputState>,
    /// Active condition controls, released when switching sessions.
    filter_editors: Vec<filters::FilterEditor>,
    /// Monotonic row identity across all tab drafts.
    next_filter_id: usize,
    /// Editable Browse page-size control.
    limit: Entity<InputState>,
    /// Editable Browse start-offset control.
    offset: Entity<InputState>,
    /// Shared SQL editor whose text is saved per tab.
    sql: Entity<EditorState>,
    /// Owned event/observation registrations kept alive for the workspace lifetime.
    _subscriptions: Vec<Subscription>,
    /// Latest whole-process resident memory sample in bytes, or unavailable.
    memory_bytes: Option<u64>,
    /// Owns periodic sampling independently of queries; dropping the workspace cancels it.
    _memory_task: Task<()>,
    /// One serial metadata poller, cancelled when the workspace is dropped.
    _source_watch_task: Task<()>,
    /// Explicit source reload lifecycle and metadata-sample invalidation.
    reload: freshness::ReloadState,

    /// Copy worker and feedback, independent of query lifecycle and per-tab state.
    clipboard: clipboard::ClipboardState,
    /// The running or last export of a complete result to a file, and its status text.
    export: export::ExportState,

    // Status and shared request counter. Each tab owns its per-mode query lifecycle
    // (`state::Request`), so hidden tabs keep their work running.
    /// One first-batch sizing task, dropped when the active session or query changes.
    sizing_task: Option<sizing::SizingTask>,
    /// Independent cancellation token for native file inspection work.
    opening_cancel: Cancellation,
    /// Monotonic counter issuing request identities and cache recency stamps.
    generation: u64,
    /// Current user-facing progress, range, cancellation or failure message.
    status: Status,
    /// Whether the current status should use the error color.
    error: bool,

    // Optional panels and selected-cell expansion.
    /// Independent Parquet metadata presentation and cancellation lifecycle.
    file_info: file_info::InfoView,
    /// Column statistics panel with its own request lifecycle and width.
    stats: stats::StatsView,
    /// Whether to render the SQL panel; synchronized with the active tab mode.
    sql_open: bool,
    /// Selected cell, pending SQL cell, expanded nodes and width of the value inspector.
    inspector: inspector::InspectorState,
    /// Preferred metadata panel width, retained across sections, files and panel closure.
    file_info_width: Pixels,
    /// SQL editor height set by dragging the panel's bottom edge; shared by every tab
    /// and retained across Browse/SQL switches.
    sql_height: Pixels,
    /// Large-file projection dialog awaiting user confirmation.
    column_picker: Option<columns::ColumnPicker>,
    /// Parquet files larger than this many bytes open through the column picker.
    large_file_bytes: u64,
    /// Zoom level in percent that the pixel sizes above were last scaled for.
    zoom_percent: u16,
}

impl Workspace {
    /// Create the shared controls, virtualized table and event subscriptions.
    ///
    /// Wraps existing backend sources in tab state and automatically loads the first
    /// Browse page when available. Sorting resets the applied offset; double-clicking a cell
    /// retains the Arrow array needed by the inspector. Empty registries start in the
    /// file-opening view. File inspection and query execution use background work.
    /// Nonempty startup paths enter the shared file-opening flow after controls exist.
    /// Registers a window appearance subscription so later OS light/dark changes refresh
    /// the active theme without rebuilding the workspace.
    pub(crate) fn new(
        backend: Arc<dyn Backend>,
        results: Arc<rowglide_core::ResultStore>,
        files: Vec<PathBuf>,
        recent_store: Option<Arc<rowglide_core::RecentFiles>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let events = cx.new(|_| GridEvents);
        let table = cx.new(|cx| {
            TableState::new(
                Grid {
                    empty_label: tr!("table.empty_browse"),
                    widths: None,
                    visible: None,
                    view_id: 0,
                    header_columns: Default::default(),
                    header_anchor: None,
                    cell_range: None,
                    active_cell_row: None,
                    dragging_cells: false,
                    preview: None,
                    sql_result: None,
                    sql_snapshot: None,
                    loading: true,
                    sort: None,
                    events: events.clone(),
                    sortable: true,
                },
                window,
                cx,
            )
            .cell_selectable(true)
            .row_header(false)
            // The number gutter is display-only; re-clicking a cell keeps it selected.
            .row_selectable(false)
            .loop_selection(false)
            .col_movable(false)
        });

        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("filter.placeholder")));
        let limit = cx.new(|cx| {
            InputState::new(window, cx).default_value(BrowsePage::default().limit().to_string())
        });
        let offset = cx.new(|cx| InputState::new(window, cx).default_value("0"));
        let sql = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                // The compact query pane has no scrollable blank rows below the SQL.
                .scroll_beyond_last_line(Some(0))
                .scroll_bounce(false)
                .default_value("SELECT * FROM current_file LIMIT 100;")
        });

        let mut subscriptions = vec![
            cx.subscribe(
                &events,
                |this, _, event: &crate::clipboard::CopyRequested, cx| {
                    this.copy_cell(event.clone(), cx);
                },
            ),
            cx.subscribe_in(
                &events,
                window,
                |this, _, event: &SortRequested, window, cx| {
                    if !this
                        .active_tab()
                        .is_some_and(|tab| tab.mode == TabMode::Browse && !tab.changed)
                    {
                        return;
                    }
                    this.load_applied_query();
                    this.query.sort = event.0;
                    this.query.offset = 0;

                    this.run(window, cx);
                },
            ),
            cx.subscribe_in(
                &events,
                window,
                |this, _, event: &crate::table::FilterRequested, window, cx| {
                    this.quick_filter(event, window, cx);
                },
            ),
            cx.subscribe(
                &events,
                |this, _, event: &crate::table::StatsRequested, cx| this.open_stats(event, cx),
            ),
            // Recompute or close the statistics panel when the displayed result changes.
            cx.observe_self(|this, cx| this.sync_stats(cx)),
            cx.subscribe(
                &events,
                |this, _, event: &crate::table::ColumnVisibility, cx| {
                    this.change_column_visibility(event, cx)
                },
            ),
            cx.subscribe_in(
                &cx.entity(),
                window,
                |this, _, event: &freshness::RepairRequested, window, cx| {
                    this.repair(event.0, freshness::Trigger::Sql, window, cx);
                },
            ),
            cx.subscribe(&table, |this, table, event, cx| {
                if this.tabs.is_empty() {
                    return;
                }
                if matches!(
                    event,
                    TableEvent::SelectCell(..) | TableEvent::ClearSelection
                ) {
                    let row = table.read(cx).selected_cell().map(|(row, _)| row);
                    if table.read(cx).delegate().active_cell_row != row {
                        table.update(cx, |table, cx| {
                            table.delegate_mut().active_cell_row = row;
                            cx.notify();
                        });
                    }
                }
                let grid = table.read(cx).delegate();
                let leave_headers = match event {
                    TableEvent::SelectCell(..) => true,
                    TableEvent::RightClickedCell(_, display) => !grid
                        .schema_index(*display)
                        .is_some_and(|column| grid.header_columns.contains(&column)),
                    _ => false,
                };
                if leave_headers && grid.header_anchor.is_some() {
                    table.update(cx, |table, cx| {
                        table.delegate_mut().clear_headers();
                        cx.notify();
                    });
                }
                if let TableEvent::ColumnWidthsChanged(widths) = event {
                    this.sizing_task = None;
                    let default_width = crate::zoom::scale(cx, crate::table::DEFAULT_WIDTH);
                    let full = table.update(cx, |table, _| {
                        let grid = table.delegate_mut();
                        let count = grid.schema()?.fields().len();
                        let mut full = grid
                            .widths
                            .take()
                            .unwrap_or_else(|| vec![default_width; count]);
                        for (index, width) in widths.iter().enumerate() {
                            if let Some(slot) =
                                grid.schema_index(index).and_then(|i| full.get_mut(i))
                            {
                                *slot = *width;
                            }
                        }
                        grid.widths = Some(full.clone());
                        Some(full)
                    });
                    if let Some(tab) = this.active_tab_mut() {
                        tab.result_mut().widths = full;
                    }
                }
                if let TableEvent::DoubleClickedCell(row, col) = event {
                    this.inspect_cell(*row, *col, cx);
                }
            }),
        ];
        // Recompute navigation availability when browse drafts change.
        subscriptions.extend([
            cx.observe(&search, |_, _, cx| cx.notify()),
            cx.observe(&limit, |_, _, cx| cx.notify()),
            cx.observe(&offset, |_, _, cx| cx.notify()),
        ]);
        // Follow OS light/dark changes for the full lifetime of this workspace.
        subscriptions.push(theme::observe_system_theme(window));
        subscriptions.push(cx.observe_global::<crate::zoom::Zoom>(Self::zoom_changed));

        let mut this = Self {
            menu_bar: (!cfg!(target_os = "macos")).then(|| component::menu::AppMenuBar::new(cx)),
            tabs: backend.sources().into_iter().map(TabState::new).collect(),
            recent: welcome::RecentHistory {
                files: Vec::new(),
                store: recent_store,
                revision: 0,
            },
            active_tab: 0,
            query: BrowseQuery::default(),
            backend,
            results,
            table,
            open_focus: cx.focus_handle().tab_stop(true),
            tabs_focus: cx.focus_handle(),
            tabs_scroll: ScrollHandle::new(),
            info_tabs_scroll: ScrollHandle::new(),
            info_tabs_focus: cx.focus_handle(),
            search,
            filter_editors: Vec::new(),
            next_filter_id: 0,
            limit,
            offset,
            sql,
            _subscriptions: subscriptions,
            memory_bytes: None,
            _memory_task: Self::watch_memory(cx),
            _source_watch_task: Self::watch_sources(cx),
            reload: freshness::ReloadState::default(),
            clipboard: clipboard::ClipboardState::default(),
            export: export::ExportState::default(),
            sizing_task: None,
            opening_cancel: Cancellation::default(),
            generation: 0,
            status: Status::Message("common.ready"),
            error: false,
            sql_open: false,
            file_info: file_info::InfoView::new(window, cx),
            inspector: inspector::InspectorState::new(crate::zoom::scale(cx, 320.)),
            file_info_width: crate::zoom::scale(cx, 480.),
            stats: stats::StatsView::new(crate::zoom::scale(cx, 360.)),
            sql_height: controls::SQL_HEIGHT * crate::zoom::factor(cx),
            column_picker: None,
            large_file_bytes: columns::LARGE_FILE_BYTES,
            zoom_percent: crate::zoom::percent_of(cx),
        };

        if !this.tabs.is_empty() {
            this.load_applied_query();
            this.sync_controls_from_tab(window, cx);
            let source = this.active_tab().map(|tab| &tab.source);
            crate::sql_completion::install(&this.sql, source, cx);
            this.run(window, cx);
        }
        this.focus_content(window, cx);
        this.refresh_file_menu(cx);
        this.load_recent(cx);
        this.open_paths(files, window, cx);
        this
    }

    /// Rescale every pixel size the user dragged or that was measured at the previous
    /// zoom level, so layouts keep their proportions after zooming.
    ///
    /// Covers the inspector and detail panel widths, the SQL editor height, the live
    /// grid's column widths and the widths saved in every tab's Browse and SQL session.
    /// A pending first-batch measurement used the old font size, so it is restarted.
    /// The menu is refreshed so its zoom label and enabled items match the new level.
    fn zoom_changed(&mut self, cx: &mut Context<Self>) {
        let percent = crate::zoom::percent_of(cx);
        if percent == self.zoom_percent {
            return;
        }
        let ratio = f32::from(percent) / f32::from(self.zoom_percent);
        self.zoom_percent = percent;
        self.inspector.width *= ratio;
        self.file_info_width *= ratio;
        self.stats.width *= ratio;
        self.sql_height *= ratio;
        let rescale = |widths: &mut Option<Vec<Pixels>>| {
            for width in widths.iter_mut().flatten() {
                *width *= ratio;
            }
        };
        for tab in &mut self.tabs {
            rescale(&mut tab.browse_result.widths);
            rescale(&mut tab.sql_result.widths);
        }
        self.table.update(cx, |table, cx| {
            rescale(&mut table.delegate_mut().widths);
            table.refresh(cx);
        });
        self.file_info.refresh_layout(cx);
        if self.sizing_task.take().is_some() {
            self.size_columns(cx);
        }
        self.refresh_file_menu(cx);
        cx.notify();
    }

    /// Synchronize the native menu or reload the in-window bar after file state changes.
    fn refresh_file_menu(&self, cx: &mut Context<Self>) {
        crate::menu::refresh(&self.recent.files, !self.tabs.is_empty(), cx);
        if let Some(bar) = &self.menu_bar {
            bar.update(cx, |bar, cx| bar.reload(cx));
        }
    }

    /// Borrow the selected tab, or `None` in the empty workspace.
    ///
    /// `active_tab` is kept in range by `state::remove_tab` and `switch_tab`; returning
    /// an option keeps late events and completions from panicking after the last tab
    /// closes.
    fn active_tab(&self) -> Option<&TabState> {
        self.tabs.get(self.active_tab)
    }

    /// Mutably borrow the selected tab, or `None` in the empty workspace.
    fn active_tab_mut(&mut self) -> Option<&mut TabState> {
        self.tabs.get_mut(self.active_tab)
    }

    /// Replace shared input/editor text with the active tab's saved drafts.
    ///
    /// This synchronizes controls only; it neither applies drafts to the backend query
    /// nor starts a request. Call after changing the active tab or normalized drafts.
    /// The empty workspace leaves the controls unchanged.
    pub(super) fn sync_controls_from_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        self.search.update(cx, |state, cx| {
            state.set_value(tab.drafts.search.clone(), window, cx)
        });
        self.limit.update(cx, |state, cx| {
            state.set_value(tab.drafts.limit.clone(), window, cx)
        });
        self.offset.update(cx, |state, cx| {
            state.set_value(tab.drafts.offset.clone(), window, cx)
        });
        self.sql
            .update(cx, |state, cx| state.set_value(tab.sql.clone(), window, cx));
        self.sync_filter_editors(window, cx);
    }
}

#[cfg(test)]
impl Workspace {
    /// Test-only: borrow the active tab; panics (failing the test) when there is none.
    fn current(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }

    /// Test-only: mutably borrow the active tab; panics (failing the test) when there is none.
    fn current_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active_tab]
    }
}

impl Drop for Workspace {
    /// Request cancellation of reloads and any pending file inspection.
    ///
    /// Tab queries are cancelled when their `state::Request` values drop with the tabs.
    /// This only signals tokens; worker-owned resources perform their own cleanup as
    /// background tasks observe cancellation.
    fn drop(&mut self) {
        self.reload.cancel.cancel();
        self.opening_cancel.cancel();
    }
}

impl Render for Workspace {
    /// Compose the empty-file view or the active file's complete workspace layout.
    ///
    /// The populated view places Folder Tabs above the toolbar, optional SQL editor,
    /// virtualized table, optional inspector and compact status/navigation bar. Query
    /// execution remains in event handlers rather than this render method.
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self
            .keyboard_root(cx)
            .relative()
            .on_drop(cx.listener(Self::drop_files))
            .when_some(self.menu_bar.clone(), |root, bar| {
                root.child(
                    div()
                        .h(rems(1.75))
                        .flex_shrink_0()
                        .px_2()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().tab_bar)
                        .child(bar),
                )
            });
        if self.column_picker.is_some() {
            return root
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .size_full()
                .flex()
                .flex_col()
                .child(self.render_column_picker(cx))
                .child(self.render_file_drop_hint(cx))
                .into_any_element();
        }
        let Some(tab) = self.active_tab() else {
            return root
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .size_full()
                .flex()
                .flex_col()
                .child(self.render_welcome(cx))
                .child(
                    div()
                        .min_h(rems(1.75))
                        .px_5()
                        .py(rems(0.125))
                        .border_t_1()
                        .border_color(cx.theme().status_bar_border)
                        .bg(cx.theme().status_bar)
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(self.render_memory(cx)),
                )
                .child(self.render_file_drop_hint(cx))
                .into_any_element();
        };
        let mut content = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.render_toolbar(tab, cx))
            .when(tab.changed, |s| s.child(self.render_source_warning(cx)));

        if self.sql_open {
            content = content.child(self.render_sql(tab, cx));
        } else {
            if tab.filters_open {
                content = content.child(self.render_filters(tab, cx));
            }
            let applied = self.applied_filters_label();
            if !applied.is_empty() {
                content = content.child(
                    div()
                        .px_5()
                        .py_1()
                        .text_xs()
                        .overflow_hidden()
                        .text_ellipsis()
                        .id("applied-filters")
                        .tooltip({
                            let applied = applied.clone();
                            move |window, cx| {
                                component::tooltip::Tooltip::new(applied.clone()).build(window, cx)
                            }
                        })
                        .child(applied),
                );
            }
        }

        let table = self.table.read(cx);
        let gutter = table.delegate().gutter_width(cx);
        let horizontal_scroll = table.horizontal_scroll_handle.clone();

        // The table fills the remaining space beside the optional inspector.
        let mut body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ResizePanel>, _, cx| {
                    let maximum = (event.bounds.size.width * 0.65).max(px(1.));
                    let (width, minimum) = match event.drag(cx) {
                        ResizePanel::Inspector => {
                            (&mut this.inspector.width, crate::zoom::scale(cx, 240.))
                        }
                        ResizePanel::FileInfo => {
                            (&mut this.file_info_width, crate::zoom::scale(cx, 320.))
                        }
                        ResizePanel::Stats => (&mut this.stats.width, crate::zoom::scale(cx, 280.)),
                    };
                    *width = (event.bounds.right() - event.event.position.x)
                        .clamp(minimum.min(maximum), maximum);
                    cx.notify();
                }),
            )
            .child(
                self.keyboard_grid(cx)
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .text_sm()
                    .child(
                        DataTable::new(&self.table)
                            .accessibility_label(tr!("a11y.data_table"))
                            .scrollbar_visible(true, false)
                            // Stop at the first and last row without exposing overscroll space.
                            .scroll_bounce(false)
                            .stripe(false)
                            .bordered(false)
                            .with_size(crate::zoom::table_size(cx)),
                    )
                    .child(
                        // The handle supplies the overflow range; only the horizontal bar stays visible.
                        div()
                            .absolute()
                            .left(gutter)
                            .right_0()
                            .bottom_0()
                            .h(Scrollbar::width())
                            .child(
                                Scrollbar::horizontal(&horizontal_scroll)
                                    .viewport_from_layout()
                                    .mode(ScrollbarMode::Always),
                            ),
                    ),
            );
        if let Some(target) = &self.stats.target {
            body = body.child(self.render_stats(target, cx));
        } else if tab.info.open && tab.source.parquet.is_some() {
            body = body.child(self.render_file_info(tab, cx));
        } else if let Some((name, array, row)) = self.inspector.selected.clone() {
            body = body.child(self.render_inspector(name, array, row, cx));
        }

        content = content.child(body).child(self.render_status(tab, cx));

        root.size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .font_family(".SystemUIFont")
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_shrink_0()
                    .bg(cx.theme().tab_bar)
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.render_tabs(cx)))
                    .child(self.render_open_button(cx)),
            )
            .child(content)
            .child(self.render_file_drop_hint(cx))
            .into_any_element()
    }
}

/// Register workspace key bindings after GPUI Kit registers its component bindings.
pub(crate) fn init(cx: &mut App) {
    actions::init(cx);
}
