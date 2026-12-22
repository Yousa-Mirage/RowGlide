//! Compact filter panel layout using the existing GPUI Kit controls.

use super::{DayPicker, Edit, alternatives_exclude_nothing, operator_label};
use crate::{
    i18n::tr,
    workspace::{Workspace, state::FilterDraft},
};
use gpui_kit::component::{
    ActiveTheme, Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    calendar::Calendar,
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
    popover::Popover,
    select::Select,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use rowglide_core::{FilterKind, filter_kind, filter_operators};

/// Width of the leading AND / OR labels, reserved in every row so controls line up.
const GUTTER: Rems = rems(1.75);

/// Width of the column selects, including an alternative's indentation.
const COLUMN: Rems = rems(13.75);

impl Workspace {
    /// Build a height-bounded, scrollable editor; every control modifies drafts only.
    /// `tab` is the active tab, resolved once by the caller.
    pub(in crate::workspace) fn render_filters(
        &self,
        tab: &crate::workspace::state::TabState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocked = tab.changed || self.reload.source == Some(tab.source.id);
        let dirty = !self.browse_draft(cx).matches_query(&tab.browse);
        let can_add = !blocked
            && tab
                .source
                .schema
                .fields()
                .iter()
                .any(|field| filter_kind(field.data_type()).is_some());
        div()
            .key_context("RowglideBrowse")
            .px_5()
            .py_2()
            .flex()
            .flex_col()
            .gap_2()
            .flex_shrink_0()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_xs().child(tr!("filters.search")))
                    .child(
                        div().flex_1().max_w(rems(25.0)).child(
                            Input::new(&self.search)
                                .id("browse-filter")
                                .aria_label(tr!("a11y.filter"))
                                .small()
                                .disabled(blocked || !self.has_search_columns()),
                        ),
                    )
                    .when(!self.has_search_columns(), |s| {
                        s.child(div().text_xs().child(tr!("filters.no_text")))
                    })
                    .when(dirty, |s| {
                        s.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr!("filters.unapplied")),
                        )
                    }),
            )
            .when(!tab.drafts.filters.is_empty(), |panel| {
                panel.child(
                    div()
                        .flex()
                        .gap_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(div().w(GUTTER))
                        .child(div().w(COLUMN).child(tr!("filters.column")))
                        .child(div().w(rems(9.0)).child(tr!("filters.operator")))
                        .child(div().flex_1().child(tr!("filters.value"))),
                )
            })
            .child(
                div()
                    .id("filter-rows")
                    .test_support()
                    .max_h(rems(14.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(
                        tab.drafts
                            .filters
                            .chunk_by(|_, next| next.or)
                            .enumerate()
                            .map(|(index, group)| {
                                self.render_filter_group(tab, index, group, blocked, cx)
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("add-filter")
                            .small()
                            .label(tr!("filters.add"))
                            .disabled(!can_add)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_filter(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("clear-filters")
                            .small()
                            .label(tr!("filters.clear"))
                            .disabled(blocked || tab.drafts.filters.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(tab) = this.active_tab_mut() {
                                    tab.drafts.filters.clear();
                                }
                                this.filter_editors.clear();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr!("filters.help")),
                    )
                    .child(
                        Button::new("discard-filters")
                            .small()
                            .label(tr!("common.cancel"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.discard_filter_drafts(window, cx)
                            })),
                    )
                    .child(
                        Button::new("apply-filters")
                            .small()
                            .primary()
                            .label(tr!("common.apply"))
                            .disabled(blocked)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.apply_filter(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Render the alternatives of group number `index`, warning when they exclude nothing.
    ///
    /// `tab` is the active tab that owns `group`.
    fn render_filter_group(
        &self,
        tab: &crate::workspace::state::TabState,
        index: usize,
        group: &[FilterDraft],
        blocked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_1()
            .children(group.iter().enumerate().map(|(position, row)| {
                let joined = match (index, position) {
                    (0, 0) => None,
                    (_, 0) => Some(tr!("filters.and")),
                    _ => Some(tr!("filters.or")),
                };
                self.render_filter_row(tab, row, position > 0, joined, blocked, cx)
            }))
            .when(alternatives_exclude_nothing(group), |rows| {
                rows.child(
                    div()
                        .id(("filter-group-hint", index))
                        .test_support()
                        .pl(GUTTER)
                        .ml_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("filters.or_not_equals")),
                )
            })
            .into_any_element()
    }

    /// Render one stable row with type-dependent operators and a raw or boolean value editor.
    ///
    /// `tab` is the active tab that owns `row`. Rows after a group's first are `indented`;
    /// `joined` is the word connecting the row to the one above, absent on the first row.
    fn render_filter_row(
        &self,
        tab: &crate::workspace::state::TabState,
        row: &FilterDraft,
        indented: bool,
        joined: Option<SharedString>,
        blocked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source = tab.source.id;
        let id = row.id;
        let editor = self.filter_editors.iter().find(|editor| editor.id == id);
        // Editors are rebuilt with every draft change, so a row without one only exists
        // for the frame before that rebuild; it shows a disabled placeholder.
        let columns = match editor {
            Some(editor) => Select::new(&editor.column)
                .id(("filter-column", id))
                .small()
                .w_full()
                .menu_width(rems(22.5))
                .search_placeholder(tr!("filters.column_search"))
                .accessibility_label(tr!("filters.column"))
                .disabled(blocked)
                .into_any_element(),
            None => Button::new(("filter-column", id))
                .small()
                .label(tr!("filters.column"))
                .disabled(true)
                .into_any_element(),
        };
        let choices = filter_operators(&row.data_type)
            .iter()
            .map(|op| (Some(*op), false))
            .chain([(None, false), (None, true)])
            .collect::<Vec<_>>();
        let current = (row.op, row.negated);
        let weak = cx.entity().downgrade();
        let operators = Button::new(("filter-operator", id))
            .small()
            .label(operator_label(row.op, row.negated))
            .accessibility_label(tr!("filters.operator"))
            .disabled(blocked)
            .dropdown_menu(move |mut menu, _, _| {
                for &(op, negated) in &choices {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(operator_label(op, negated))
                            .checked((op, negated) == current)
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.edit_filter(
                                        source,
                                        id,
                                        Edit::Operator(op, negated),
                                        window,
                                        cx,
                                    )
                                });
                            }),
                    );
                }
                menu
            });
        let mut value = div().flex_1().min_w(rems(8.75));
        if row.op.is_some() {
            if filter_kind(&row.data_type) == Some(FilterKind::Boolean) {
                let weak = cx.entity().downgrade();
                let selected = row.value == "true";
                value = value.child(
                    Button::new(("filter-boolean", id))
                        .small()
                        .label(if selected {
                            tr!("filters.true")
                        } else {
                            tr!("filters.false")
                        })
                        .accessibility_label(tr!("filters.value"))
                        .disabled(blocked)
                        .dropdown_menu(move |mut menu, _, _| {
                            for boolean in [true, false] {
                                let weak = weak.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(if boolean {
                                        tr!("filters.true")
                                    } else {
                                        tr!("filters.false")
                                    })
                                    .checked(selected == boolean)
                                    .on_click(
                                        move |_, window, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.edit_filter(
                                                    source,
                                                    id,
                                                    Edit::Boolean(boolean),
                                                    window,
                                                    cx,
                                                )
                                            });
                                        },
                                    ),
                                );
                            }
                            menu
                        }),
                );
            } else if let Some(editor) = self.filter_editors.iter().find(|editor| editor.id == id) {
                value = value.flex().items_center().gap_1().child(
                    div().flex_1().min_w_0().child(
                        Input::new(&editor.input)
                            .small()
                            .aria_label(tr!("filters.value"))
                            .disabled(blocked),
                    ),
                );
                if let Some(picker) = &editor.picker {
                    value = value.child(self.render_day_picker(id, picker, blocked, cx));
                }
            }
        }
        div()
            .id(("filter-row", id))
            .test_support()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .flex_wrap()
            .child(
                div()
                    .w(GUTTER)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .when(indented, |label| label.text_right())
                    .children(joined),
            )
            .child(
                div()
                    .w(COLUMN)
                    .when(indented, |column| column.pl_4())
                    .overflow_hidden()
                    .child(columns),
            )
            .child(div().w(rems(9.0)).child(operators))
            .child(value)
            .child(
                Button::new(("add-alternative", id))
                    .small()
                    .ghost()
                    .label(tr!("filters.add_or"))
                    .tooltip(tr!("filters.add_or_hint"))
                    .disabled(blocked)
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.add_alternative(id, window, cx)
                        }),
                    ),
            )
            .child(
                Button::new(("remove-filter", id))
                    .small()
                    .ghost()
                    .icon(IconName::Close)
                    .accessibility_label(tr!("filters.remove"))
                    .tooltip(tr!("filters.remove"))
                    .disabled(blocked)
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_filter(id, cx))),
            )
            .into_any_element()
    }

    /// Calendar button for row `id`, opening gpui-kit's day calendar in a right-aligned
    /// popover. Blocked rows keep it closed and disabled; open state lives in `picker`.
    fn render_day_picker(
        &self,
        id: usize,
        picker: &DayPicker,
        blocked: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let calendar = picker.calendar.clone();
        Popover::new(("filter-calendar", id))
            .anchor(Anchor::TopRight)
            .open(picker.open && !blocked)
            .on_open_change(move |open, _, cx| {
                let _ = weak.update(cx, |this, cx| this.set_day_picker(id, *open, cx));
            })
            .trigger(
                Button::new(("filter-calendar-button", id))
                    .small()
                    .ghost()
                    .icon(IconName::Calendar)
                    .accessibility_label(tr!("filters.pick_day"))
                    .tooltip(tr!("filters.pick_day"))
                    .disabled(blocked),
            )
            .content(move |_, _, _| {
                Calendar::new(&calendar)
                    .border_0()
                    .rounded_none()
                    .p_0()
                    .w(rems(14.0))
            })
    }
}
