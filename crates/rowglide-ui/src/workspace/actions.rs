//! Scoped keyboard commands and focus restoration for the workspace.

use super::{TabMode, Workspace};
use crate::clipboard::CopyRequested;
use crate::menu::{
    CloseTab, OpenFiles, OpenFolder, OpenRecent, OpenSqlHelp, SetLanguage, SetTheme,
};
use gpui_kit::base::actions::{SelectDown, SelectNextColumn, SelectPrevColumn, SelectUp};
use gpui_kit::component::input::ShowCompletions;
use gpui_kit::*;
use rowglide_core::CopyFormat;

/// Copy the focused data grid's selected cell without its display truncation.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(super) struct CopyCell;
/// Copy the focused data grid's selected cell using JSON serialization.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(super) struct CopyJson;
/// Open the focused data grid's selected cell in the inspector.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(super) struct InspectCell;
/// Focus the Browse filter without applying its draft or changing modes.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(super) struct Find;
/// Execute the SQL draft when the active file is in SQL mode.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(super) struct RunSql;
/// Dismiss one workspace panel or selection after focused popups have handled Escape.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(super) struct Dismiss;

/// Leave the SQL editor for the next visible keyboard control.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(super) struct NextControl;
/// Leave the SQL editor for the previous visible keyboard control.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(super) struct PreviousControl;

/// Install bindings after component initialization, using Cmd on macOS and Ctrl elsewhere.
pub(super) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-f"
            } else {
                "ctrl-f"
            },
            Find,
            Some("RowglideBrowse > Input"),
        ),
        KeyBinding::new("tab", ShowCompletions, Some("RowglideSql > Input")),
        KeyBinding::new("shift-tab", PreviousControl, Some("RowglideSql > Input")),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-space"
            } else {
                "ctrl-space"
            },
            ShowCompletions,
            Some("RowglideSql > Input"),
        ),
        KeyBinding::new("escape", Dismiss, Some("RowglideInfo > DataTable")),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-enter"
            } else {
                "ctrl-enter"
            },
            RunSql,
            Some("RowglideSql > Input"),
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-c"
            } else {
                "ctrl-c"
            },
            CopyCell,
            Some("RowglideGrid > DataTable"),
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-shift-c"
            } else {
                "ctrl-shift-c"
            },
            CopyJson,
            Some("RowglideGrid > DataTable"),
        ),
        KeyBinding::new("enter", InspectCell, Some("RowglideGrid > DataTable")),
        KeyBinding::new("space", InspectCell, Some("RowglideGrid > DataTable")),
        KeyBinding::new("escape", Dismiss, Some("RowglideGrid > DataTable")),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-f"
            } else {
                "ctrl-f"
            },
            Find,
            Some("Rowglide"),
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-enter"
            } else {
                "ctrl-enter"
            },
            RunSql,
            Some("Rowglide"),
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-w"
            } else {
                "ctrl-w"
            },
            CloseTab,
            Some("Rowglide"),
        ),
        KeyBinding::new("escape", Dismiss, Some("Rowglide")),
    ]);
}

impl Workspace {
    /// Attach workspace commands to both the empty view and populated layout.
    pub(super) fn keyboard_root(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("workspace")
            .key_context("Rowglide")
            .on_action(|_: &NextControl, window, cx| window.focus_next(cx))
            .on_action(|_: &PreviousControl, window, cx| window.focus_prev(cx))
            .on_action(
                cx.listener(|this, _: &base::input::Escape, window, cx| this.dismiss(window, cx)),
            )
            .on_action(cx.listener(|this, _: &Find, window, cx| {
                if let Some(tab) = this.active_tab_mut()
                    && tab.mode == TabMode::Browse
                {
                    tab.filters_open = true;
                    let changed = tab.changed;
                    if this.has_search_columns() && !changed {
                        this.search.focus_handle(cx).focus(window, cx);
                    }
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &RunSql, window, cx| {
                if this
                    .active_tab()
                    .is_some_and(|tab| tab.mode == TabMode::Sql)
                {
                    this.run_sql(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &OpenFiles, window, cx| this.open_files(window, cx)))
            .on_action(
                cx.listener(|this, _: &OpenFolder, window, cx| this.open_folders(window, cx)),
            )
            .on_action(cx.listener(|this, action: &OpenRecent, window, cx| {
                this.open_paths(vec![action.0.clone()], window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(tab) = this.tabs.get(this.active_tab) {
                    this.close_tab(tab.source.id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, action: &SetTheme, window, cx| {
                crate::theme::set_preference(action.0, cx);
                crate::theme::sync_selected_theme(window, cx);
                this.refresh_file_menu(cx);
            }))
            .on_action(cx.listener(|this, action: &SetLanguage, window, cx| {
                crate::i18n::set_language(action.0, cx);
                this.refresh_file_menu(cx);
                cx.notify();
                if !this.tabs.is_empty() {
                    this.search.update(cx, |input, cx| {
                        input.set_placeholder(crate::i18n::tr!("filter.placeholder"), window, cx)
                    });
                }
            }))
            .on_action(cx.listener(|_, _: &OpenSqlHelp, window, cx| {
                crate::sql_help::open(window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &crate::updates::ToggleAutomaticCheck, _, cx| {
                    crate::updates::toggle_automatic(cx);
                    this.refresh_file_menu(cx);
                }),
            )
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(cx.listener(|this, _: &CopyCell, window, cx| {
                this.copy_selected(CopyFormat::Value, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyJson, window, cx| {
                this.copy_selected(CopyFormat::Json, window, cx)
            }))
            .on_action(cx.listener(|this, _: &InspectCell, window, cx| {
                if this.table.focus_handle(cx).is_focused(window)
                    && let Some((row, col)) = this.table.read(cx).selected_cell()
                {
                    this.inspect_cell(row, col, cx);
                }
            }))
    }

    /// Enter cell selection on the first arrow press; subsequent movement stays with TableState.
    /// The upstream table defaults back to row selection after clearing or replacing results.
    fn start_cell_navigation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.table.focus_handle(cx).is_focused(window) {
            return;
        }
        if self.table.read(cx).delegate().cell_range.is_some() {
            self.table.update(cx, |table, cx| {
                table.delegate_mut().clear_cell_range();
                cx.notify();
            });
        }
        if self.table.read(cx).selected_cell().is_none() {
            if self.table.read(cx).delegate().copy_target(0, 0).is_some() {
                self.table
                    .update(cx, |table, cx| table.set_selected_cell(0, 0, cx));
            }
            cx.stop_propagation();
        }
    }

    /// Scope the main grid and initialize cell navigation before upstream arrow handlers run.
    pub(super) fn keyboard_grid(&self, cx: &mut Context<Self>) -> Div {
        let table = self.table.clone();
        let release = move |_: &MouseUpEvent, _: &mut Window, cx: &mut App| {
            if table.read(cx).delegate().dragging_cells {
                table.update(cx, |table, _| table.delegate_mut().dragging_cells = false);
            }
        };
        div()
            .on_mouse_up(MouseButton::Left, release.clone())
            .on_mouse_up_out(MouseButton::Left, release)
            .key_context("RowglideGrid")
            .capture_action(cx.listener(|this, _: &SelectDown, window, cx| {
                this.start_cell_navigation(window, cx)
            }))
            .capture_action(
                cx.listener(|this, _: &SelectUp, window, cx| {
                    this.start_cell_navigation(window, cx)
                }),
            )
            .capture_action(cx.listener(|this, _: &SelectNextColumn, window, cx| {
                this.start_cell_navigation(window, cx)
            }))
            .capture_action(cx.listener(|this, _: &SelectPrevColumn, window, cx| {
                this.start_cell_navigation(window, cx)
            }))
    }

    /// Capture an immutable typed copy target only while the main table owns focus.
    fn copy_selected(&mut self, format: CopyFormat, window: &mut Window, cx: &mut Context<Self>) {
        if !self.table.focus_handle(cx).is_focused(window) {
            cx.propagate();
            return;
        }
        let table = self.table.read(cx);
        if let Some(range) = crate::clipboard::range::RangeCopy::capture(table.delegate(), cx) {
            self.copy_cell(CopyRequested::Range(range, format), cx);
            return;
        }
        let target = table
            .selected_cell()
            .and_then(|(row, col)| table.delegate().copy_target(row, col));
        if let Some(target) = target {
            self.copy_cell(CopyRequested::Cell { target, format }, cx);
        }
    }

    /// Open a valid cell, retaining Arrow buffers or requesting an asynchronous SQL cache read.
    pub(super) fn inspect_cell(&mut self, row: usize, col: usize, cx: &mut Context<Self>) {
        if self
            .table
            .read(cx)
            .delegate()
            .copy_target(row, col)
            .is_none()
        {
            return;
        }
        let Some(col) = self.table.read(cx).delegate().schema_index(col) else {
            return;
        };
        self.close_file_info(cx);
        self.close_stats(cx);
        self.inspector.selected = self
            .table
            .read(cx)
            .delegate()
            .row(row)
            .map(|(batch, local)| {
                (
                    batch.schema().field(col).name().clone(),
                    batch.column(col).clone(),
                    local,
                )
            });
        self.inspector.pending_cell = self.inspector.selected.is_none().then_some((row, col));
        self.inspector.expand_defaults();
        cx.notify();
    }

    /// Restore focus to the visible data grid, or the Open files button after the last tab closes.
    pub(super) fn focus_content(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            self.open_focus.focus(window, cx);
        } else {
            self.table.focus_handle(cx).focus(window, cx);
        }
    }

    /// Close exactly one detail panel, otherwise clear the main cell selection.
    pub(super) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stats.is_open() {
            self.close_stats(cx);
        } else if self.active_tab().is_some_and(|tab| tab.info.open) {
            self.close_file_info(cx);
        } else if self.inspector.selected.is_some() || self.inspector.pending_cell.is_some() {
            self.inspector.selected = None;
            self.inspector.pending_cell = None;
        } else if self.table.read(cx).delegate().header_anchor.is_some() {
            self.table.update(cx, |table, cx| {
                table.delegate_mut().clear_headers();
                cx.notify();
            });
        } else if self.table.read(cx).delegate().cell_range.is_some()
            || !matches!(
                self.table.read(cx).selection(),
                component::table::TableSelection::None
            )
        {
            self.table.update(cx, |table, cx| {
                table.delegate_mut().clear_cell_range();
                table.clear_selection(cx);
            });
        } else {
            cx.propagate();
            return;
        }
        self.focus_content(window, cx);
        cx.notify();
    }
}

/// Choose the tab an unmodified Left, Right, Home or End selects, before gpui-kit's
/// tab list sees the key in its bubble phase.
///
/// Call from a capture-phase key listener around a `TabBar`. gpui-kit only moves focus
/// between tabs (wrapping at either end) and leaves selection to Enter or Space; Rowglide
/// selects as focus moves and clamps at the ends. Returns the new index for the caller to
/// select, letting gpui-kit move focus to the same tab. When the key would not change the
/// selection (an end was reached) the event is stopped so focus does not wrap away from the
/// selected tab. Modified and unrelated keys, and empty groups, return `None` untouched.
pub(super) fn capture_tab_key(
    event: &KeyDownEvent,
    current: usize,
    count: usize,
    cx: &mut App,
) -> Option<usize> {
    if event.keystroke.modifiers.modified() {
        return None;
    }
    let next = tab_destination(&event.keystroke.key, current, count)?;
    if next == current {
        cx.stop_propagation();
        return None;
    }
    Some(next)
}

/// Return the next active tab for unmodified navigation keys, clamping at either end.
/// Empty groups and unrelated keys have no destination.
pub(super) fn tab_destination(key: &str, current: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    match key {
        "left" => Some(current.saturating_sub(1)),
        "right" => Some(current.saturating_add(1).min(last)),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}
