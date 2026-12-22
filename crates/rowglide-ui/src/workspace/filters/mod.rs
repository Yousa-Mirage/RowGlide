//! Per-tab predicate editing and applied-condition presentation.

mod columns;
mod render;
#[cfg(test)]
mod tests;

use super::{
    Workspace,
    state::{BrowseDraft, FilterDraft},
};
use crate::i18n::{tr, tr_string};
use columns::{ColumnChoices, column_choices};
use gpui_kit::component::calendar::{CalendarEvent, CalendarState, Date};
use gpui_kit::component::input::InputState;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::*;
use jiff::civil;
use rowglide_core::{CompareOp, FilterCondition, FilterKind, filter_kind, filter_operators};

/// Active row controls and their subscriptions; dropping it releases all editor listeners.
pub(super) struct FilterEditor {
    /// Stable identity from the saved draft, independent of list position.
    id: usize,
    /// Searchable column select; its menu is virtualized, so wide schemas stay responsive.
    column: Entity<SelectState<ColumnChoices>>,
    /// Raw literal input; numeric parsing happens only on Apply.
    input: Entity<InputState>,
    /// Popup day picker for date and timestamp columns; `None` for every other kind.
    picker: Option<DayPicker>,
    /// Writes input changes back into the owning tab's draft.
    _subscription: Subscription,
    /// Applies a confirmed column choice to the owning row through [`Edit::Column`].
    _column_subscription: Subscription,
}

/// Popup calendar that writes one chosen day into a temporal value input.
/// It only edits the raw draft text; whole years and months are still typed by hand.
struct DayPicker {
    /// gpui-kit calendar shown in the popover; synchronized from the input when opened.
    calendar: Entity<CalendarState>,
    /// Whether the popover is shown; controlled so that choosing a day closes it.
    open: bool,
    /// Writes the selected day into the input; dropped together with the editor.
    _subscription: Subscription,
}

/// Leading calendar position recognized in a draft literal when the picker opens.
#[derive(Debug, PartialEq, Eq)]
enum Leading {
    /// `YYYY-MM-DD`: a valid day that the calendar selects.
    Day(civil::Date),
    /// `YYYY-MM` without a valid day: the month the calendar shows, nothing selected.
    Month(i32, u8),
}

/// One bounded menu selection, applied only to its captured source and row identity.
#[derive(Clone)]
enum Edit {
    /// Replace the column and reset incompatible operator/value drafts.
    Column(usize),
    /// Select a comparison or explicit null test.
    Operator(Option<CompareOp>, bool),
    /// Select a boolean without requiring typed text.
    Boolean(bool),
}

impl Workspace {
    /// Capture live value inputs, including edits whose observation callback has not run yet.
    /// The empty workspace has no drafts.
    pub(super) fn filter_drafts(&self, cx: &App) -> Vec<FilterDraft> {
        let Some(tab) = self.active_tab() else {
            return Vec::new();
        };
        tab.drafts
            .filters
            .iter()
            .cloned()
            .map(|mut row| {
                if let Some(editor) = self
                    .filter_editors
                    .iter()
                    .find(|editor| editor.id == row.id)
                {
                    row.value = editor.input.read(cx).value().to_string();
                }
                row
            })
            .collect()
    }

    /// Explain an empty successful page without claiming an unknown match count.
    pub(super) fn browse_empty_label(&self, query: &rowglide_core::BrowseQuery) -> SharedString {
        if query.offset > 0 {
            tr!("filters.offset_empty")
        } else if !query.search.is_empty() || !query.filters.is_empty() {
            tr!("filters.no_match")
        } else {
            tr!("table.empty_browse")
        }
    }

    /// Whether the active source contains any searchable decoded text column.
    pub(super) fn has_search_columns(&self) -> bool {
        self.active_tab().is_some_and(|tab| {
            tab.source
                .schema
                .fields()
                .iter()
                .any(|field| filter_kind(field.data_type()) == Some(FilterKind::Text))
        })
    }

    /// Recreate active controls from saved raw drafts after session restoration.
    /// Each subscription is scoped to a source ID and stable row ID; old controls cannot
    /// mutate another tab after switching, deleting a row or reloading the source.
    /// Column labels are built once per call and shared by every row's select.
    pub(super) fn sync_filter_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_editors.clear();
        let Some(tab) = self.active_tab() else {
            return;
        };
        let source = tab.source.id;
        let choices = column_choices(&tab.source.schema);
        for row in tab.drafts.filters.clone() {
            let id = row.id;
            let current = row.column;
            let column = cx.new(|cx| {
                let delegate = ColumnChoices::new(choices.clone());
                let selected = delegate.row_of(current);
                SelectState::new(delegate, selected, window, cx).searchable(true)
            });
            let column_subscription = cx.subscribe_in(
                &column,
                window,
                move |this, _, event: &SelectEvent<ColumnChoices>, window, cx| {
                    if let SelectEvent::Confirm(Some(choice)) = event
                        && *choice != current
                    {
                        this.edit_filter(source, id, Edit::Column(*choice), window, cx);
                    }
                },
            );
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(row.value)
                    .placeholder(if row.op == Some(CompareOp::Like) {
                        tr!("filters.like_hint")
                    } else {
                        value_hint(&row.data_type)
                    })
            });
            let subscription = cx.observe(&input, move |this, input, cx| {
                if let Some(tab) = this.tabs.iter_mut().find(|tab| tab.source.id == source)
                    && let Some(row) = tab.drafts.filters.iter_mut().find(|row| row.id == id)
                {
                    row.value = input.read(cx).value().to_string();
                    cx.notify();
                }
            });
            let picker = matches!(
                filter_kind(&row.data_type),
                Some(FilterKind::Date | FilterKind::Timestamp)
            )
            .then(|| Self::day_picker(id, &input, window, cx));
            self.filter_editors.push(FilterEditor {
                id,
                column,
                input,
                picker,
                _subscription: subscription,
                _column_subscription: column_subscription,
            });
        }
    }

    /// Create the calendar for row `id`. Choosing a day replaces the input's leading date
    /// (keeping any typed time of day), closes the popover and returns focus to the input;
    /// it edits the draft only and never applies the filter.
    fn day_picker(
        id: usize,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DayPicker {
        let calendar = cx.new(|cx| CalendarState::new(window, cx));
        let input = input.clone();
        let subscription = cx.subscribe_in(
            &calendar,
            window,
            move |this, _, event: &CalendarEvent, window, cx| {
                let CalendarEvent::Selected(Date::Single(Some(day))) = event else {
                    return;
                };
                let text = with_day(&input.read(cx).value(), *day);
                input.update(cx, |input, cx| input.set_value(text, window, cx));
                input.focus_handle(cx).focus(window, cx);
                if let Some(picker) = this
                    .filter_editors
                    .iter_mut()
                    .find(|editor| editor.id == id)
                    .and_then(|editor| editor.picker.as_mut())
                {
                    picker.open = false;
                }
                cx.notify();
            },
        );
        DayPicker {
            calendar,
            open: false,
            _subscription: subscription,
        }
    }

    /// Show or hide row `id`'s calendar. Opening selects the day the input starts with,
    /// or shows its `YYYY-MM` month; otherwise the calendar keeps its last month.
    /// Rows without a picker and stale row IDs are ignored.
    fn set_day_picker(&mut self, id: usize, open: bool, cx: &mut Context<Self>) {
        let Some(editor) = self
            .filter_editors
            .iter_mut()
            .find(|editor| editor.id == id)
        else {
            return;
        };
        let text = editor.input.read(cx).value().to_string();
        let Some(picker) = editor.picker.as_mut() else {
            return;
        };
        picker.open = open;
        if open {
            picker.calendar.update(cx, |calendar, cx| {
                match leading_date(&text) {
                    Some(Leading::Day(day)) => {
                        calendar.apply_date(Date::Single(Some(day)));
                    }
                    Some(Leading::Month(year, month)) => {
                        calendar.apply_date(Date::Single(None));
                        calendar.select_year(year);
                        calendar.select_month(month);
                    }
                    None => {
                        calendar.apply_date(Date::Single(None));
                    }
                }
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Add a condition using the first supported source column without a fixed count limit.
    pub(super) fn add_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let drafts = self.browse_draft(cx);
        let id = self.next_filter_id;
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        tab.drafts = drafts;
        let Some((column, field)) = tab
            .source
            .schema
            .fields()
            .iter()
            .enumerate()
            .find(|(_, field)| filter_kind(field.data_type()).is_some())
        else {
            return;
        };
        let data_type = field.data_type().clone();
        tab.drafts.filters.push(FilterDraft {
            id,
            or: false,
            column,
            op: Some(default_operator(&data_type)),
            negated: false,
            value: default_value(&data_type),
            data_type,
        });
        self.next_filter_id += 1;
        self.sync_filter_editors(window, cx);
        if let Some(editor) = self.filter_editors.last() {
            editor.input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Insert an alternative (OR) below row `id` and focus its value input.
    ///
    /// It starts with the same column and operator, except that null tests and ≠ (whose
    /// alternatives would match nearly every row) give way to the column's usual operator.
    /// Stale row IDs are ignored.
    fn add_alternative(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mut drafts = self.browse_draft(cx);
        let Some(position) = drafts.filters.iter().position(|row| row.id == id) else {
            return;
        };
        let new = self.next_filter_id;
        let row = &drafts.filters[position];
        let row = FilterDraft {
            id: new,
            or: true,
            column: row.column,
            op: row
                .op
                .filter(|op| *op != CompareOp::NotEquals)
                .or(Some(default_operator(&row.data_type))),
            negated: false,
            value: default_value(&row.data_type),
            data_type: row.data_type.clone(),
        };
        drafts.filters.insert(position + 1, row);
        if let Some(tab) = self.active_tab_mut() {
            tab.drafts = drafts;
        }
        self.next_filter_id += 1;
        self.sync_filter_editors(window, cx);
        if let Some(editor) = self.filter_editors.iter().find(|editor| editor.id == new) {
            editor.input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Remove row `id`. When it started a group, its first alternative takes its place, so
    /// the remaining alternatives never join the group above.
    fn remove_filter(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab_mut()
            && let Some(position) = tab.drafts.filters.iter().position(|row| row.id == id)
        {
            let removed = tab.drafts.filters.remove(position);
            if let Some(next) = tab.drafts.filters.get_mut(position) {
                next.or &= removed.or;
            }
        }
        self.filter_editors.retain(|editor| editor.id != id);
        cx.notify();
    }

    /// Apply a menu choice to a still-current row; never dispatch a query implicitly.
    /// Editors are rebuilt afterwards; a column change returns focus to the row's new
    /// column select so keyboard users stay on the control they used.
    fn edit_filter(
        &mut self,
        source: usize,
        id: usize,
        edit: Edit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if tab.source.id != source {
            return;
        }
        let schema = tab.source.schema.clone();
        let Some(row) = tab.drafts.filters.iter_mut().find(|row| row.id == id) else {
            return;
        };
        let refocus = matches!(edit, Edit::Column(_));
        match edit {
            Edit::Column(column) => {
                let Some(field) = schema.fields().get(column) else {
                    return;
                };
                let Some(kind) = filter_kind(field.data_type()) else {
                    return;
                };
                let previous = filter_kind(&row.data_type);
                row.column = column;
                row.data_type = field.data_type().clone();
                if row
                    .op
                    .is_some_and(|op| !filter_operators(&row.data_type).contains(&op))
                {
                    row.op = Some(CompareOp::Equals);
                }
                if previous != Some(kind) {
                    row.value = default_value(&row.data_type);
                }
            }
            Edit::Operator(op, negated) => {
                row.op = op;
                row.negated = negated;
            }
            Edit::Boolean(value) => row.value = value.to_string(),
        }
        self.sync_filter_editors(window, cx);
        if refocus && let Some(editor) = self.filter_editors.iter().find(|editor| editor.id == id) {
            editor.column.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Add a cell's quick filter to the active tab's drafts and apply them.
    ///
    /// Ignores requests from a stale table session, outside Browse and for a changed
    /// source. The condition is appended as its own group after the current drafts
    /// (including unapplied edits) unless an equal single-condition group is drafted, then the drafts are applied
    /// exactly like Apply: every row is validated, Quick Search text is included, the
    /// offset returns to zero because the conditions changed, and sorting is kept. An
    /// invalid unapplied row reports its error and leaves the previous result in place,
    /// while the new row stays in the drafts.
    pub(super) fn quick_filter(
        &mut self,
        event: &crate::table::FilterRequested,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.view_id != self.table.read(cx).delegate().view_id {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.mode != super::TabMode::Browse || tab.changed {
            return;
        }
        let Some(row) = draft_of(&event.condition, &tab.source.schema, self.next_filter_id) else {
            return;
        };
        let mut drafts = self.browse_draft(cx);
        if !drafts
            .filters
            .chunk_by(|_, next| next.or)
            .any(|group| matches!(group, [row] if row.condition().as_ref() == Ok(&event.condition)))
        {
            drafts.filters.push(row);
            self.next_filter_id += 1;
        }
        if let Some(tab) = self.active_tab_mut() {
            tab.drafts = drafts;
        }
        self.sync_filter_editors(window, cx);
        self.apply_filter(window, cx);
    }

    /// Restore all Browse drafts from the last successful query and close the editor.
    /// This does not cancel an executing query; query cancellation is a separate action.
    pub(super) fn discard_filter_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let query = tab.browse.clone();
        let schema = tab.source.schema.clone();
        let mut filters = Vec::new();
        for group in &query.filters {
            let start = filters.len();
            for condition in group.conditions() {
                let Some(mut row) = draft_of(condition, &schema, self.next_filter_id) else {
                    continue;
                };
                row.or = filters.len() > start;
                filters.push(row);
                self.next_filter_id += 1;
            }
        }
        if let Some(tab) = self.active_tab_mut() {
            tab.drafts = BrowseDraft {
                filters,
                search: query.search,
                limit: query
                    .limit
                    .unwrap_or(rowglide_core::BrowsePage::default().limit())
                    .to_string(),
                offset: query.offset.to_string(),
            };
            tab.filters_open = false;
        }
        self.sync_controls_from_tab(window, cx);
        self.table.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Format applied predicates with quoted text, preserving NULL versus empty strings.
    /// The visual summary is clipped by layout; the tooltip retains the complete text.
    /// The empty workspace has no applied predicates and yields an empty label.
    pub(super) fn applied_filters_label(&self) -> String {
        let Some(tab) = self.active_tab() else {
            return String::new();
        };
        let mut labels = Vec::new();
        if !tab.browse.search.is_empty() {
            labels.push(format!("{} {:?}", tr!("filters.search"), tab.browse.search));
        }
        for group in &tab.browse.filters {
            let alternatives = group
                .conditions()
                .iter()
                .filter_map(|condition| condition_label(condition, &tab.source.schema))
                .collect::<Vec<_>>();
            match alternatives.as_slice() {
                [] => {}
                [label] => labels.push(label.clone()),
                _ => labels.push(format!(
                    "({})",
                    alternatives.join(&format!(" {} ", tr!("filters.or")))
                )),
            }
        }
        if labels.is_empty() {
            String::new()
        } else {
            tr_string!("filters.applied", conditions = labels.join(" · "))
        }
    }
}

/// Format an applied condition with quoted text; `None` when its column no longer exists.
fn condition_label(condition: &FilterCondition, schema: &arrow_schema::Schema) -> Option<String> {
    let field = schema.fields().get(condition.column())?;
    let (op, value) = match condition {
        FilterCondition::Compare { op, value, .. } => (
            operator_label(Some(*op), false),
            match value {
                rowglide_core::FilterValue::Text(text) => format!(" {text:?}"),
                _ => format!(" {}", value.input()),
            },
        ),
        FilterCondition::IsNull { negated, .. } => (operator_label(None, *negated), String::new()),
    };
    Some(format!("{} {}{}", field.name(), op, value))
}

/// Operator a new condition on a column of this type starts with.
fn default_operator(data_type: &arrow_schema::DataType) -> CompareOp {
    if filter_kind(data_type) == Some(FilterKind::Text) {
        CompareOp::Contains
    } else {
        CompareOp::Equals
    }
}

/// Literal a new condition starts with: a selected boolean, otherwise empty text.
fn default_value(data_type: &arrow_schema::DataType) -> String {
    if filter_kind(data_type) == Some(FilterKind::Boolean) {
        "true".into()
    } else {
        String::new()
    }
}

/// Whether one group offers several ≠ conditions on the same column as alternatives.
/// Such a group matches nearly every non-null row, which is rarely what was meant.
fn alternatives_exclude_nothing(group: &[FilterDraft]) -> bool {
    let mut columns = group
        .iter()
        .filter(|row| row.op == Some(CompareOp::NotEquals))
        .map(|row| row.column)
        .collect::<Vec<_>>();
    columns.sort_unstable();
    columns.windows(2).any(|pair| pair[0] == pair[1])
}

/// Recreate an editable draft row with identity `id`, starting its own group, from a
/// validated condition.
///
/// The value is the condition's canonical literal text. Returns `None` when the
/// condition's column no longer exists in `schema`.
fn draft_of(
    condition: &FilterCondition,
    schema: &arrow_schema::Schema,
    id: usize,
) -> Option<FilterDraft> {
    let field = schema.fields().get(condition.column())?;
    let (op, negated, value) = match condition {
        FilterCondition::Compare { op, value, .. } => (Some(*op), false, value.input()),
        FilterCondition::IsNull { negated, .. } => (None, *negated, String::new()),
    };
    Some(FilterDraft {
        id,
        or: false,
        column: condition.column(),
        data_type: field.data_type().clone(),
        op,
        negated,
        value,
    })
}

/// Localize comparisons while keeping familiar mathematical symbols compact.
fn operator_label(op: Option<CompareOp>, negated: bool) -> SharedString {
    match op {
        None if negated => tr!("filters.not_null"),
        None => tr!("filters.is_null"),
        Some(CompareOp::Equals) => "=".into(),
        Some(CompareOp::NotEquals) => "≠".into(),
        Some(CompareOp::GreaterThan) => ">".into(),
        Some(CompareOp::GreaterThanOrEqual) => "≥".into(),
        Some(CompareOp::LessThan) => "<".into(),
        Some(CompareOp::LessThanOrEqual) => "≤".into(),
        Some(CompareOp::Contains) => tr!("filters.contains"),
        Some(CompareOp::StartsWith) => tr!("filters.starts"),
        Some(CompareOp::Like) => tr!("filters.like"),
        Some(CompareOp::EndsWith) => tr!("filters.ends"),
    }
}

/// Show the accepted literal forms for the column type; temporal hints also say that a
/// coarser literal names a whole period. Localized text is never used as type logic.
fn value_hint(data_type: &arrow_schema::DataType) -> SharedString {
    use arrow_schema::DataType;
    match rowglide_core::filter_data_type(data_type) {
        DataType::Date32 | DataType::Date64 => tr!("filters.hint_date"),
        DataType::Timestamp(_, Some(_)) => tr!("filters.hint_timestamp_zoned"),
        DataType::Timestamp(_, None) => tr!("filters.hint_timestamp"),
        DataType::Time32(_) | DataType::Time64(_) => tr!("filters.hint_time"),
        _ => tr!("filters.value"),
    }
}

/// Recognize a leading `YYYY-MM-DD` or `YYYY-MM` in a draft literal, ignoring leading
/// whitespace. Years start at 1 and months are 1-12; a day that does not exist in its
/// month falls back to the month. Anything else, including a bare year, yields `None`.
fn leading_date(text: &str) -> Option<Leading> {
    let text = text.trim_start();
    let number = |range: std::ops::Range<usize>| {
        text.get(range)
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|digits| digits.parse::<u32>().ok())
    };
    let dash = |index: usize| text.as_bytes().get(index) == Some(&b'-');
    let year = number(0..4)
        .and_then(|year| i32::try_from(year).ok())
        .filter(|year| *year >= 1)?;
    let month = dash(4)
        .then(|| number(5..7))
        .flatten()
        .filter(|month| (1..=12).contains(month))?;
    let day = dash(7).then(|| number(8..10)).flatten().and_then(|day| {
        civil::Date::new(
            i16::try_from(year).ok()?,
            i8::try_from(month).ok()?,
            i8::try_from(day).ok()?,
        )
        .ok()
    });
    match day {
        Some(day) => Some(Leading::Day(day)),
        None => u8::try_from(month)
            .ok()
            .map(|month| Leading::Month(year, month)),
    }
}

/// Replace the literal's leading `YYYY-MM-DD` with `day`, keeping whatever follows it
/// (such as a timestamp's time of day). Without a leading day the result is `day` alone.
fn with_day(text: &str, day: civil::Date) -> String {
    let trimmed = text.trim_start();
    let rest = match leading_date(trimmed) {
        Some(Leading::Day(_)) => trimmed.get(10..).unwrap_or_default(),
        _ => "",
    };
    format!("{}{rest}", day.strftime("%Y-%m-%d"))
}
