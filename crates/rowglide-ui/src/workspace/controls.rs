//! File navigation, browse controls, SQL editor, and status bar.

use crate::i18n::{tr, tr_string};

use super::{TabMode, Workspace};
use gpui_kit::component::{
    ActiveTheme, Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    input::{Editor, Input},
    menu::{DropdownMenu, PopupMenuItem},
    resizable::{HandleEdge, resize_handle},
    tab::{Tab, TabBar},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use rowglide_core::{BrowsePage, BrowseQuery};

/// SQL editor height before the user first drags the panel's bottom edge.
pub(super) const SQL_HEIGHT: Pixels = px(95.);
/// Smallest SQL editor height, a little taller than the floating small Run query button
/// (24 px). gpui-kit's code editor always lays out at least two rows (2 × 19.5 px at the
/// 13 px mono size) plus 8 px vertical padding and its border, so a shorter box would let
/// the line-number gutter spill below the editor.
const SQL_MIN_HEIGHT: Pixels = px(58.);
/// Largest share of the window height the SQL editor may take, leaving room for results.
const SQL_MAX_SHARE: f32 = 0.6;
/// Padding between the SQL editor and the panel's draggable bottom edge.
const SQL_PANEL_PADDING: Pixels = px(12.);

/// Clamp a dragged SQL editor `height` between [`SQL_MIN_HEIGHT`] (scaled by the zoom
/// `factor`) and
/// [`SQL_MAX_SHARE`] of the window's `viewport` height; the minimum wins in a tiny window.
fn sql_height(height: Pixels, viewport: Pixels, factor: f32) -> Pixels {
    let minimum = SQL_MIN_HEIGHT * factor;
    height.clamp(minimum, (viewport * SQL_MAX_SHARE).max(minimum))
}

impl Workspace {
    /// Build Folder Tabs for registered sources and select the active file.
    ///
    /// Clicking another tab restores its session. Each close button uses the stable
    /// source ID and stops propagation so closing does not also select a shifted tab.
    /// gpui-kit gives each tab its own focus and moves it with the arrow keys; the
    /// wrapper tracks `tabs_focus` (so it contains the focused tab) and selects the file
    /// the key moves to in the capture phase, before gpui-kit moves focus there too.
    pub(super) fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.tabs_focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let Some(index) =
                    super::actions::capture_tab_key(event, this.active_tab, this.tabs.len(), cx)
                else {
                    return;
                };
                this.switch_tab(index, window, cx);
                this.tabs_scroll.scroll_to_item(index);
                cx.notify();
            }))
            // Folder Tabs have fixed pixel heights, so their rem-sized labels stop
            // growing at 125 % zoom instead of overflowing the tabs.
            .child(crate::zoom::limit_rems(
                crate::zoom::TAB_REM_LIMIT,
                TabBar::new("open-file-tabs")
                    .track_scroll(&self.tabs_scroll)
                    .folder()
                    .selected_index(self.active_tab)
                    .children(self.tabs.iter().map(|tab| {
                        let source = tab.source.id;
                        Tab::new()
                            .label(if tab.changed {
                                tr_string!("files.changed_tab", name = tab.source.name)
                            } else {
                                tab.source.name.clone()
                            })
                            .focus_visible(|style| style.border_1().border_color(cx.theme().ring))
                            .suffix(
                                Button::new(("close-file-tab", source))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .tab_stop(false)
                                    .accessibility_label(tr!("files.close", name = tab.source.name))
                                    .tooltip(tr!("files.close", name = tab.source.name))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.close_tab(source, window, cx);
                                        this.focus_content(window, cx);
                                    })),
                            )
                    }))
                    .on_click(cx.listener(|this, index: &usize, window, cx| {
                        this.switch_tab(*index, window, cx);
                    })),
            ))
    }

    /// Remove or restore display columns together without changing the query or its Arrow batches.
    pub(super) fn change_column_visibility(
        &mut self,
        event: &crate::table::ColumnVisibility,
        cx: &mut Context<Self>,
    ) {
        let changed = self.table.update(cx, |table, cx| {
            let grid = table.delegate_mut();
            let Some(schema) = grid.schema() else {
                return false;
            };
            let count = schema.fields().len();
            if event.view_id != grid.view_id
                || event.columns.is_empty()
                || event.columns.last().is_some_and(|&i| i >= count)
            {
                return false;
            }
            let mut columns = grid.visible.take().unwrap_or_else(|| (0..count).collect());
            if event.show {
                columns.extend(&event.columns);
                columns.sort_unstable();
                columns.dedup();
            } else {
                columns.retain(|column| !event.columns.contains(column));
            }
            grid.visible = (columns.len() < count).then_some(columns);
            grid.clear_headers();
            table.delegate_mut().clear_cell_range();
            table.clear_selection(cx);
            table.refresh(cx);
            cx.notify();
            true
        });
        if changed {
            self.inspector.pending_cell = None;
            self.inspector.selected = None;
            self.inspector.expanded.clear();
            cx.notify();
        }
    }

    /// Offer to restore all hidden fields or a single named field in schema order.
    fn hidden_columns_button(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let grid = self.table.read(cx).delegate();
        let visible = grid.visible.as_ref()?;
        let schema = grid.schema()?;
        let count = schema.fields().len().checked_sub(visible.len())?;
        let view_id = grid.view_id;
        let table = self.table.clone();
        Some(
            Button::new("hidden-columns")
                .small()
                .label(tr!("table.hidden_columns", count = count))
                .dropdown_menu(move |mut menu, _, cx| {
                    let grid = table.read(cx).delegate();
                    let Some(visible) = &grid.visible else {
                        return menu;
                    };
                    if grid.view_id != view_id {
                        return menu;
                    }
                    let hidden: std::collections::BTreeSet<_> = (0..schema.fields().len())
                        .filter(|column| visible.binary_search(column).is_err())
                        .collect();
                    let restore =
                        |label: SharedString, columns: std::collections::BTreeSet<usize>| {
                            let events = grid.events.clone();
                            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                events.update(cx, |_, cx| {
                                    cx.emit(crate::table::ColumnVisibility {
                                        view_id,
                                        columns: columns.clone(),
                                        show: true,
                                    });
                                });
                            })
                        };
                    menu = menu
                        .scrollable(true)
                        .item(restore(tr!("table.show_all_columns"), hidden.clone()))
                        .separator();
                    for column in hidden {
                        menu = menu.item(restore(
                            schema.field(column).name().clone().into(),
                            [column].into(),
                        ));
                    }
                    menu
                }),
        )
    }

    /// Build the compact Browse filter, Limit/Offset, Apply/Load all/Reset and SQL toggle row.
    ///
    /// SQL mode disables Browse inputs and actions. Apply validates drafts before
    /// querying; Load all does the same after setting the range to
    /// [`BrowsePage::all`]; Reset restores the default first page. Toggling modes restores the
    /// other mode's independent state without automatically executing SQL. `tab` is
    /// the active tab, resolved once by the caller.
    pub(super) fn render_toolbar(
        &self,
        tab: &super::state::TabState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let border = cx.theme().border;
        let sql_mode = tab.mode == TabMode::Sql;
        let blocked = tab.changed || self.reload.source == Some(tab.source.id);
        div()
            .key_context("RowglideBrowse")
            .px_5()
            .py_2()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(border)
            .flex_shrink_0()
            .child(
                Button::new("filters-toggle")
                    .small()
                    .label(tr!("filters.count", count = tab.browse.filters.len()))
                    .disabled(sql_mode || blocked)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(tab) = this.active_tab_mut() {
                            tab.filters_open = !tab.filters_open;
                        }
                        cx.notify();
                    })),
            )
            .child(
                // Label and input wrap together.
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_xs().child(tr!("browse.limit")))
                    .child(
                        div().w(rems(5.0)).flex_shrink_0().child(
                            Input::new(&self.limit)
                                .id("browse-limit")
                                .aria_label(tr!("browse.limit"))
                                .small()
                                .disabled(sql_mode || blocked),
                        ),
                    ),
            )
            .child(
                // Label and input wrap together.
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_xs().child(tr!("browse.offset")))
                    .child(
                        div().w(rems(5.0)).flex_shrink_0().child(
                            Input::new(&self.offset)
                                .id("browse-offset")
                                .aria_label(tr!("browse.offset"))
                                .small()
                                .disabled(sql_mode || blocked),
                        ),
                    ),
            )
            .child(
                Button::new("filter")
                    .small()
                    .label(tr!("common.apply"))
                    .disabled(sql_mode || blocked)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.apply_filter(window, cx);
                    })),
            )
            .child(
                Button::new("load-all")
                    .small()
                    .label(tr!("browse.load_all"))
                    .disabled(sql_mode || blocked)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.load_all(window, cx);
                    })),
            )
            .child(
                Button::new("reset")
                    .small()
                    .label(tr!("common.reset"))
                    .disabled(sql_mode || blocked)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let Some(tab) = this.active_tab_mut() else {
                            return;
                        };
                        tab.drafts = super::state::BrowseDraft::default();
                        let schema_revision = tab.source.schema_revision;
                        this.query = BrowseQuery {
                            source: this.query.source,
                            schema_revision,
                            limit: Some(BrowsePage::default().limit()),
                            ..Default::default()
                        };

                        this.reset_inputs(window, cx);
                        this.sync_filter_editors(window, cx);

                        this.run(window, cx);
                    })),
            )
            .children(self.hidden_columns_button(cx))
            // Right-aligned on the first row; when a narrow window or a large zoom wraps
            // the toolbar, the group moves to the next row and stays right-aligned.
            .child(
                div()
                    .ml_auto()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.export_button(cx))
                    .when(tab.source.parquet.is_some(), |group| {
                        group.child(
                            Button::new("file-info-toggle")
                                .disabled(blocked)
                                .small()
                                .label(if tab.info.open {
                                    tr!("info.hide")
                                } else {
                                    tr!("info.open")
                                })
                                .tooltip(tr!("info.tooltip"))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_file_info(cx))),
                        )
                    })
                    .child(
                        Button::new("sql-toggle")
                            .small()
                            .label(if self.sql_open {
                                tr!("common.browse")
                            } else {
                                SharedString::new_static("SQL")
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.switch_mode(window, cx)),
                            ),
                    ),
            )
    }

    /// Build the compact SQL panel: the editor with the explicit Run query action
    /// floating over its bottom-right corner, above a draggable bottom edge.
    ///
    /// Dragging the edge sets the shared editor height, clamped by [`sql_height`]. The
    /// button follows the editor in focus order and keeps its size; long text on the
    /// editor's last visible lines can pass beneath it. Browse pagination controls do
    /// not govern SQL. `tab` is the active tab.
    pub(super) fn render_sql(
        &self,
        tab: &super::state::TabState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .relative()
            .px_4()
            .pt_3()
            .pb(SQL_PANEL_PADDING * crate::zoom::factor(cx))
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(
                div()
                    .relative()
                    .on_drag_move(cx.listener(
                        |this, event: &DragMoveEvent<super::ResizeSql>, window, cx| {
                            // The pointer holds the panel's bottom edge, below the padding.
                            let factor = crate::zoom::factor(cx);
                            let height = event.event.position.y
                                - event.bounds.top()
                                - SQL_PANEL_PADDING * factor;
                            this.sql_height =
                                sql_height(height, window.viewport_size().height, factor);
                            cx.notify();
                        },
                    ))
                    .child(
                        div().key_context("RowglideSql").child(
                            Editor::new(&self.sql)
                                .aria_label(tr!("a11y.sql_editor"))
                                .h(self.sql_height),
                        ),
                    )
                    .child(
                        div().absolute().right_3().bottom_2().child(
                            Button::new("run")
                                .disabled(
                                    tab.changed || self.reload.source == Some(tab.source.id),
                                )
                                .small()
                                .primary()
                                .label(tr!("sql.run"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_sql(window, cx);
                                })),
                        ),
                    ),
            )
            .child(
                resize_handle("sql-divider", Axis::Vertical)
                    .inside(HandleEdge::Trailing)
                    .on_drag(super::ResizeSql, |drag, _, _, cx| cx.new(|_| drag.clone())),
            )
    }

    /// Build the compact status bar with mode, errors, reload/cancel and navigation.
    ///
    /// Browse-only Previous/Next buttons use the applied page and reject pending drafts
    /// or busy queries. Missing cached results can be reloaded explicitly. Status text
    /// reports actual retained ranges rather than an uncomputed source total. `tab` is
    /// the active tab.
    pub(super) fn render_status(
        &self,
        tab: &super::state::TabState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let border = cx.theme().status_bar_border;
        div()
            .min_h(rems(1.75))
            .px_5()
            .py(rems(0.125))
            .border_t_1()
            .border_color(border)
            .bg(cx.theme().status_bar)
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(if self.error {
                        cx.theme().red
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(format!(
                        "{} · {}",
                        if self.sql_open {
                            SharedString::new_static("SQL")
                        } else {
                            tr!("common.browse")
                        },
                        self.status
                    )),
            )
            .when_some(self.clipboard.message.clone(), |s, message| {
                s.child(
                    div()
                        .max_w(rems(22.5))
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_xs()
                        .child(message),
                )
            })
            .when_some(self.export.message.clone(), |s, message| {
                s.child(
                    div()
                        .id("export-status")
                        .max_w(rems(30.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_xs()
                        .child(message.clone())
                        .tooltip(move |window, cx| Tooltip::new(message.clone()).build(window, cx)),
                )
            })
            .children(self.cancel_export_button(cx))
            .when(
                !self.busy()
                    && !tab.changed
                    && !self.table.read(cx).delegate().has_result()
                    && (!self.sql_open || tab.last_sql.is_some()),
                |s| {
                    s.child(
                        Button::new("reload-result")
                            .small()
                            .ghost()
                            .label(tr!("query.reload"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.load_applied_query();
                                this.run(window, cx);
                            })),
                    )
                },
            )
            .when(self.busy(), |s| {
                s.child(
                    Button::new("cancel")
                        .small()
                        .ghost()
                        .label(tr!("common.cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                )
            })
            // Browse navigation replaces the current page; it never appends rows.
            .when(!self.sql_open, |s| {
                s.child(
                    Button::new("previous-page")
                        .small()
                        .ghost()
                        .label(tr!("common.previous"))
                        .disabled(!self.can_turn_page(false, cx))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.turn_page(false, window, cx)),
                        ),
                )
                .child(
                    Button::new("next-page")
                        .small()
                        .ghost()
                        .label(tr!("common.next"))
                        .disabled(!self.can_turn_page(true, cx))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.turn_page(true, window, cx)),
                        ),
                )
            })
            .when_some(
                super::file_info::source_counts(&tab.source),
                |bar, label| {
                    bar.child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                },
            )
            .when(!self.sql_open && !tab.browse.filters.is_empty(), |bar| {
                bar.child(
                    div()
                        .text_xs()
                        .child(tr!("filters.count", count = tab.browse.filters.len())),
                )
            })
            .child(self.render_memory(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{SQL_MAX_SHARE, SQL_MIN_HEIGHT, sql_height};
    use gpui_kit::px;

    /// Dragged heights stop at the button-sized minimum and at 60% of the window, and the
    /// minimum still wins when the window is too short for the share.
    #[test]
    fn sql_height_clamps_to_button_minimum_and_window_share() {
        assert_eq!(sql_height(px(10.), px(800.), 1.), SQL_MIN_HEIGHT);
        assert_eq!(sql_height(px(200.), px(800.), 1.), px(200.));
        assert_eq!(sql_height(px(700.), px(800.), 1.), px(800.) * SQL_MAX_SHARE);
        assert_eq!(sql_height(px(300.), px(50.), 1.), SQL_MIN_HEIGHT);
        assert_eq!(sql_height(px(10.), px(800.), 2.), SQL_MIN_HEIGHT * 2.);
    }
}
