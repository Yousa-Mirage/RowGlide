//! Searchable column choices for the filter column select.
//!
//! Wide sources can have thousands of filterable columns. gpui-kit's `Select` renders
//! its menu through a virtualized list, so only visible rows are laid out; this
//! delegate keeps one shared label list per editor rebuild, so many condition rows do
//! not each copy every label.

use crate::cells;
use arrow_schema::Schema;
use gpui_kit::component::IndexPath;
use gpui_kit::component::searchable_list::{SearchableListDelegate, SearchableListItem};
use gpui_kit::{App, SharedString, Task, Window};
use rowglide_core::filter_kind;
use std::rc::Rc;

/// One filterable source column offered in the select.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ColumnChoice {
    /// Position of the column in the source schema; the value a confirmed choice reports.
    index: usize,
    /// `name · type` label shown in the menu and trigger and matched by search.
    label: SharedString,
}

impl SearchableListItem for ColumnChoice {
    type Value = usize;

    /// The `name · type` label, which search matches case-insensitively.
    fn title(&self) -> SharedString {
        self.label.clone()
    }

    /// The source schema index of this column.
    fn value(&self) -> &usize {
        &self.index
    }
}

/// Build the choices for every column of `schema` that supports typed filters, in
/// schema order. Nested and other unsupported columns are left out.
pub(super) fn column_choices(schema: &Schema) -> Rc<[ColumnChoice]> {
    schema
        .fields()
        .iter()
        .enumerate()
        .filter(|(_, field)| filter_kind(field.data_type()).is_some())
        .map(|(index, field)| ColumnChoice {
            index,
            label: format!(
                "{} · {}",
                field.name(),
                cells::type_label(field.data_type())
            )
            .into(),
        })
        .collect()
}

/// Select delegate over shared column choices with an optional search filter.
pub(super) struct ColumnChoices {
    /// Every filterable column, shared by all rows built in one editor rebuild.
    all: Rc<[ColumnChoice]>,
    /// Positions in `all` matching the current query; `None` shows every choice.
    matched: Option<Vec<usize>>,
}

impl ColumnChoices {
    /// Show every choice in `all`, with no search applied.
    pub(super) fn new(all: Rc<[ColumnChoice]>) -> Self {
        Self { all, matched: None }
    }

    /// Row of the choice for source column `column` in the unfiltered list, if that
    /// column is filterable; used as the select's initial selection.
    pub(super) fn row_of(&self, column: usize) -> Option<IndexPath> {
        self.all
            .iter()
            .position(|choice| choice.index == column)
            .map(|row| IndexPath::default().row(row))
    }

    /// Keep only choices whose label contains `query`, ignoring case; an empty query
    /// restores the full list.
    fn search(&mut self, query: &str) {
        self.matched = (!query.is_empty()).then(|| {
            let query = query.to_lowercase();
            self.all
                .iter()
                .enumerate()
                .filter(|(_, choice)| choice.label.to_lowercase().contains(&query))
                .map(|(position, _)| position)
                .collect()
        });
    }

    /// Position in `all` of the visible row `row`, after any search filter.
    fn resolve(&self, row: usize) -> Option<usize> {
        match &self.matched {
            Some(matched) => matched.get(row).copied(),
            None => (row < self.all.len()).then_some(row),
        }
    }
}

impl SearchableListDelegate for ColumnChoices {
    type Item = ColumnChoice;

    /// Number of visible choices under the current query.
    fn items_count(&self, _section: usize) -> usize {
        self.matched.as_ref().map_or(self.all.len(), Vec::len)
    }

    /// Visible choice at `ix`, or `None` past the end of the filtered list.
    fn item(&self, ix: IndexPath) -> Option<&ColumnChoice> {
        self.all.get(self.resolve(ix.row)?)
    }

    /// Visible row whose choice has `value`; `None` when the query hides it.
    fn position<V>(&self, value: &V) -> Option<IndexPath>
    where
        ColumnChoice: SearchableListItem<Value = V>,
        V: PartialEq,
    {
        (0..self.items_count(0))
            .find(|&row| {
                self.item(IndexPath::default().row(row))
                    .is_some_and(|choice| choice.value() == value)
            })
            .map(|row| IndexPath::default().row(row))
    }

    /// Filter synchronously by case-insensitive label substring; see [`Self::search`].
    fn perform_search(&mut self, query: &str, _: &mut Window, _: &mut App) -> Task<()> {
        self.search(query);
        Task::ready(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_schema::{DataType, Field};

    /// Unsupported nested columns are skipped while schema indices are kept, and
    /// searching narrows the visible rows without losing those indices.
    #[test]
    fn choices_keep_schema_indices_and_filter() {
        let schema = Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new(
                "tags",
                DataType::List(Field::new_list_field(DataType::Utf8, true).into()),
                true,
            ),
            Field::new("Name", DataType::Utf8, true),
            Field::new("name_en", DataType::Utf8, true),
        ]);
        let mut choices = ColumnChoices::new(column_choices(&schema));
        assert_eq!(choices.items_count(0), 3);
        assert_eq!(choices.row_of(2), Some(IndexPath::default().row(1)));
        assert_eq!(choices.row_of(1), None);

        choices.search("NAME");
        assert_eq!(choices.items_count(0), 2);
        assert_eq!(
            choices.item(IndexPath::default().row(1)).map(|c| c.index),
            Some(3)
        );
        assert_eq!(choices.position(&3), Some(IndexPath::default().row(1)));
        assert_eq!(choices.position(&0), None);
        assert!(choices.item(IndexPath::default().row(2)).is_none());

        choices.search("");
        assert_eq!(choices.items_count(0), 3);
        assert_eq!(choices.position(&0), Some(IndexPath::default().row(0)));
    }
}
