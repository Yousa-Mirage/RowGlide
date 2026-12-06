//! Selected-cell details and expandable nested values.

use crate::i18n::tr;

use super::{ResizePanel, Workspace};
use crate::cells;
use crate::clipboard::{CopyRequested, CopyTarget, copy_menu};
use arrow_array::ArrayRef;
use gpui_kit::component::{
    ActiveTheme, IconName, Sizable,
    button::{Button, ButtonVariants},
    menu::ContextMenuExt,
    resizable::{HandleEdge, resize_handle},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::collections::HashSet;

/// Expansion path of the inspected value's root node; children append `/{index}`.
const ROOT_PATH: &str = "value";

/// Value inspector state for the displayed result; tabs keep their own saved copies.
pub(super) struct InspectorState {
    /// Selected column label, retained Arrow array and row shown in the panel.
    pub(super) selected: Option<(String, ArrayRef, usize)>,
    /// Clicked SQL cell awaiting an asynchronous cache read; cleared on session changes.
    pub(super) pending_cell: Option<(usize, usize)>,
    /// Expanded nested-value node paths for the selected cell; see `expand_defaults`.
    pub(super) expanded: HashSet<String>,
    /// Preferred panel width, shared across cells and retained while the panel is closed.
    pub(super) width: Pixels,
}

impl InspectorState {
    /// An empty inspector that opens at `width`.
    pub(super) fn new(width: Pixels) -> Self {
        Self {
            selected: None,
            pending_cell: None,
            expanded: HashSet::new(),
            width,
        }
    }

    /// Reset expansion for a newly selected cell: open the value and each of its direct
    /// children, so a list of structs shows every struct's fields, while lists, structs
    /// and maps nested inside those children stay collapsed.
    ///
    /// Without a selected value (an SQL cell whose batch is still loading) only the root
    /// opens; call again once the value arrives. Child counts are bounded by
    /// `cells::children`.
    pub(super) fn expand_defaults(&mut self) {
        self.expanded.clear();
        self.expanded.insert(ROOT_PATH.into());
        if let Some((_, array, row)) = &self.selected {
            let children = cells::children(array, *row).len();
            self.expanded
                .extend((0..children).map(|index| format!("{ROOT_PATH}/{index}")));
        }
    }
}

impl Workspace {
    /// Build a resizable panel headed by the selected column's name and Arrow type.
    ///
    /// `name` labels the source column; `row` indexes the supplied shared array. The
    /// array reference keeps data alive while the panel is visible. A close action
    /// clears the selected cell; nested expansion state is managed by `Self::tree`.
    pub(super) fn render_inspector(
        &self,
        name: String,
        array: ArrayRef,
        row: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let border = cx.theme().border;
        let events = self.table.read(cx).delegate().events.clone();
        let target = CopyTarget::Cell(array.clone(), row);
        let copy_value_events = events.clone();
        let copy_value_target = target.clone();
        let copy_json_events = events;
        let copy_json_target = target;
        div()
            .relative()
            .w(self.inspector.width)
            .max_w(relative(0.65))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .border_l_1()
            .border_color(border)
            .flex()
            .flex_col()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "{} · {}",
                                name,
                                cells::type_label(array.data_type())
                            )),
                    )
                    .child(
                        Button::new("close-inspector")
                            .small()
                            .ghost()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("inspector.close"))
                            .tooltip(tr!("inspector.close"))
                            .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
                    ),
            )
            .child(
                div()
                    .id("inspector-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_1()
                    .text_sm()
                    .child(self.tree(name, array, row, ROOT_PATH.into(), 0, cx)),
            )
            // Keep copy actions below the complete value tree so they remain available
            // after expanding nested lists, structs or maps.
            .child(
                div()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .px_3()
                    .py_2()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("copy-inspected-value")
                            .small()
                            .label(tr!("copy.value"))
                            .on_click(move |_, _, cx| {
                                copy_value_events.update(cx, |_, cx| {
                                    cx.emit(CopyRequested::Cell {
                                        target: copy_value_target.clone(),
                                        format: rowglide_core::CopyFormat::Value,
                                    });
                                });
                            }),
                    )
                    .child(
                        Button::new("copy-inspected-json")
                            .small()
                            .label(tr!("copy.json"))
                            .on_click(move |_, _, cx| {
                                copy_json_events.update(cx, |_, cx| {
                                    cx.emit(CopyRequested::Cell {
                                        target: copy_json_target.clone(),
                                        format: rowglide_core::CopyFormat::Json,
                                    });
                                });
                            }),
                    ),
            )
            .child(
                resize_handle("inspector-divider", Axis::Horizontal)
                    .inside(HandleEdge::Leading)
                    .on_drag(ResizePanel::Inspector, |drag, _, _, cx| {
                        cx.new(|_| drag.clone())
                    }),
            )
    }

    /// Render one inspector node as a single line, followed by its expanded descendants.
    ///
    /// Each line shows a disclosure arrow (lists, structs and maps only), the field
    /// name or list index in muted text, and then the value: scalars in full, wrapping
    /// when long (strings are capped by `cells::summary`) and muted when null; nested
    /// values as a muted summary such as an item or field count. The root line omits
    /// `label`, which the panel header already shows. For nested values the whole line
    /// is the disclosure button. Expanded children sit behind a vertical guide line
    /// that marks their parent.
    ///
    /// `path` identifies expansion state; recursion stops below `depth` 12. Children
    /// retain typed Arrow references and list/map child counts are capped by
    /// `cells::children`. This is a bounded recursive tree, not a virtualized or
    /// complete export of arbitrarily large nested values.
    fn tree(
        &self,
        label: String,
        array: ArrayRef,
        row: usize,
        path: String,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let children = cells::children(&array, row);
        let open = self.inspector.expanded.contains(&path);
        let has_children = !children.is_empty() && depth < 12;
        let theme = cx.theme();
        let (muted, hover_background, ring, guide) = (
            theme.muted_foreground,
            theme.accent,
            theme.ring,
            theme.border,
        );
        let target = CopyTarget::Cell(array.clone(), row);
        let events = self.table.read(cx).delegate().events.clone();
        let summary = cells::summary(&array, row);
        let null = row < array.len() && cells::is_null(array.as_ref(), row);
        // A fixed slot keeps names aligned whether or not a line has an arrow.
        let arrow = div()
            .w(rems(0.75))
            .flex_shrink_0()
            .text_xs()
            .text_color(muted)
            .when(has_children, |arrow| {
                arrow.child(if open { "▾" } else { "▸" })
            });
        let key = (depth > 0).then(|| {
            div()
                .flex_shrink_0()
                .max_w(relative(0.5))
                .truncate()
                .text_color(muted)
                .child(label.clone())
        });
        let line = if has_children {
            let click_path = path.clone();
            base::Button::new(SharedString::from(format!("expand-{path}")))
                .w_full()
                .justify_start()
                .gap_2()
                .px_2()
                .py(rems(0.25))
                .line_height(rems(1.25))
                .rounded_md()
                .hover(|style| style.bg(hover_background))
                .focus_visible(|style| style.border_1().border_color(ring))
                .child(arrow)
                .children(key)
                .child(div().min_w_0().truncate().text_color(muted).child(summary))
                .accessibility_label(tr!("a11y.toggle_node", name = label))
                .aria_expanded(open)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.inspector.expanded.remove(&click_path) {
                        this.inspector.expanded.insert(click_path.clone());
                    }
                    cx.notify();
                }))
                .into_any_element()
        } else {
            div()
                .flex()
                .items_start()
                .gap_2()
                .px_2()
                .py(rems(0.25))
                .line_height(rems(1.25))
                .rounded_md()
                .hover(|style| style.bg(hover_background))
                .when(depth > 0, |line| line.child(arrow))
                .children(key)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(null, |value| value.text_color(muted))
                        .child(summary),
                )
                .into_any_element()
        };
        let mut node = div().flex().flex_col().child(
            div()
                .id(SharedString::from(path.clone()))
                .child(line)
                .context_menu(move |menu, _, _| {
                    copy_menu(menu, Some(target.clone()), events.clone())
                }),
        );

        if open && has_children {
            // The guide line runs below the parent's arrow.
            let mut branch = div()
                .flex()
                .flex_col()
                .ml(rems(0.85))
                .pl(rems(0.25))
                .border_l_1()
                .border_color(guide);
            for (i, (label, child, row)) in children.into_iter().enumerate() {
                branch = branch.child(self.tree(
                    label,
                    child,
                    row,
                    format!("{path}/{i}"),
                    depth + 1,
                    cx,
                ));
            }
            node = node.child(branch);
        }

        node.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{InspectorState, ROOT_PATH};
    use arrow_array::{
        ArrayRef,
        builder::{ArrayBuilder, Int32Builder, ListBuilder, StructBuilder},
    };
    use arrow_schema::{ArrowError, DataType, Field, Fields};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext as _, TestAppContext, px};
    use std::sync::Arc;

    /// A one-row list holding two structs, each with a scalar and a nested list field.
    fn list_of_structs() -> Result<ArrayRef, ArrowError> {
        let tags = DataType::List(Arc::new(Field::new("item", DataType::Int32, true)));
        let fields = Fields::from(vec![
            Field::new("id", DataType::Int32, true),
            Field::new("tags", tags, true),
        ]);
        let builders: Vec<Box<dyn ArrayBuilder>> = vec![
            Box::new(Int32Builder::new()),
            Box::new(ListBuilder::new(Int32Builder::new())),
        ];
        let mut list = ListBuilder::new(StructBuilder::new(fields, builders));
        for (id, values) in [(7, &[1, 2][..]), (8, &[3][..])] {
            let item = list.values();
            item.field_builder::<Int32Builder>(0)
                .ok_or_else(|| ArrowError::SchemaError("id builder".into()))?
                .append_value(id);
            let tags = item
                .field_builder::<ListBuilder<Int32Builder>>(1)
                .ok_or_else(|| ArrowError::SchemaError("tags builder".into()))?;
            tags.values().append_slice(values);
            tags.append(true);
            item.append(true);
        }
        list.append(true);
        Ok(Arc::new(list.finish()))
    }

    /// A selected list of structs opens the list and both structs; the lists inside
    /// the structs stay collapsed, and a cell still loading opens only the root.
    #[test]
    fn defaults_open_value_and_direct_children() -> Result<(), ArrowError> {
        let mut state = InspectorState::new(px(300.));
        state.expanded.insert("value/9/9".into());
        state.expand_defaults();
        assert_eq!(state.expanded, [ROOT_PATH.to_owned()].into());

        state.selected = Some(("creators".into(), list_of_structs()?, 0));
        state.expand_defaults();
        let expected = ["value", "value/0", "value/1"].map(str::to_owned).into();
        assert_eq!(state.expanded, expected);
        assert!(!state.expanded.contains("value/0/1"));
        Ok(())
    }

    /// The rendered tree of a list of structs shows each struct's fields, including the
    /// disclosure of a list nested in a struct, which stays closed until clicked.
    #[gpui_kit::test]
    fn list_of_structs_renders_fields_but_not_deeper_lists(cx: &mut TestAppContext) {
        let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
            let (handle, view) = crate::workspace::tests::fixture(cx)?;
            let array = list_of_structs()?;
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.inspector.selected = Some(("creators".into(), array, 0));
                    view.inspector.expand_defaults();
                    cx.notify();
                });
                window.render_frame(cx);
                // Both structs are open, so their `tags` lists are rendered...
                assert!(window.find("expand-value/0/1").visible());
                assert!(window.find("expand-value/1/1").visible());
                // ...but stay closed until clicked.
                assert!(!view.read(cx).inspector.expanded.contains("value/0/1"));
                window.click("expand-value/0/1", cx);
                assert!(view.read(cx).inspector.expanded.contains("value/0/1"));
            })?;
            Ok(())
        })();
        assert!(outcome.is_ok(), "{outcome:?}");
    }
}
