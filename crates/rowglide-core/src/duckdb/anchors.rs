//! Bounded cache of sorted Browse page boundaries for keyset paging.
//!
//! A sorted Browse page with a large OFFSET makes DuckDB keep every row before the page
//! in its Top-N heap, which costs about as much as a full sort. Each sorted page records
//! the sort key and tie-break of its first and last rows; a later page of the same view
//! starts after the nearest recorded row before it (see `sql::Seek`), so paging forward
//! costs about as much as the first page. Only memory is involved: the cache is bounded
//! by `VIEWS`, `ANCHORS_PER_VIEW` and `MAX_TEXT_BYTES`, and a missing anchor simply
//! falls back to OFFSET.

use super::sql::Anchor;
use crate::BrowseQuery;
use arrow_array::{Array, RecordBatch, cast::AsArray, types};
use arrow_schema::{DataType, TimeUnit};
use duckdb::types::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
};

/// Views (source revision, search, filters and sort) whose anchors are kept; the least
/// recently used is dropped first.
const VIEWS: usize = 16;

/// Anchors kept per view, two per visited page; the earliest positions are dropped
/// first.
const ANCHORS_PER_VIEW: usize = 256;

/// Longest text sort key kept as an anchor, in bytes. Longer keys page with OFFSET, so
/// the cache stays within a few MiB.
const MAX_TEXT_BYTES: usize = 4096;

/// Anchors of one view, by position in the view's order.
struct View {
    /// The view's Browse query with its range cleared (offset 0, no limit).
    key: BrowseQuery,
    /// Anchor rows by their 0-based position in the sorted, filtered view.
    rows: BTreeMap<usize, Anchor>,
}

/// Recently used views and their anchors, most recent first.
#[derive(Default)]
pub(super) struct Anchors {
    /// Bounded by `VIEWS`; a poisoned lock is recovered, since entries stay valid.
    views: Mutex<VecDeque<View>>,
}

/// The view a Browse query reads: everything but its range.
fn view_key(query: &BrowseQuery) -> BrowseQuery {
    BrowseQuery {
        offset: 0,
        limit: None,
        ..query.clone()
    }
}

impl Anchors {
    /// The anchor nearest at or before `query.offset` in the query's view, with its
    /// position, or `None` when the query is unsorted, starts at the top or no anchor
    /// precedes it. Marks the view recently used.
    pub(super) fn nearest(&self, query: &BrowseQuery) -> Option<(usize, Anchor)> {
        if query.sort.is_none() || query.offset == 0 {
            return None;
        }
        let key = view_key(query);
        let mut views = self.views.lock().unwrap_or_else(|error| error.into_inner());
        let index = views.iter().position(|view| view.key == key)?;
        let view = views.remove(index)?;
        let found = view
            .rows
            .range(..=query.offset)
            .next_back()
            .map(|(position, anchor)| (*position, anchor.clone()));
        views.push_front(view);
        found
    }

    /// Keep `anchors` (positions in the view of `query`) for later pages, evicting the
    /// least recently used view and the earliest positions beyond the bounds.
    pub(super) fn record(&self, query: &BrowseQuery, anchors: Vec<(usize, Anchor)>) {
        if anchors.is_empty() {
            return;
        }
        let key = view_key(query);
        let mut views = self.views.lock().unwrap_or_else(|error| error.into_inner());
        let mut view = match views.iter().position(|view| view.key == key) {
            Some(index) => views.remove(index),
            None => None,
        }
        .unwrap_or_else(|| View {
            key,
            rows: BTreeMap::new(),
        });
        view.rows.extend(anchors);
        while view.rows.len() > ANCHORS_PER_VIEW {
            view.rows.pop_first();
        }
        views.push_front(view);
        views.truncate(VIEWS);
    }
}

/// The anchor for row `row` of a sorted page `batch`, whose sort key is column `key`
/// and whose last `ties` columns hold the tie-break values; `None` when the key's type
/// cannot be bound exactly (see `key_value`) or the tie-break is not an integer.
pub(super) fn anchor_at(
    batch: &RecordBatch,
    key: usize,
    ties: usize,
    row: usize,
) -> Option<Anchor> {
    let columns = batch.num_columns();
    let tie = (columns.checked_sub(ties)?..columns)
        .map(|index| integer(batch.column(index).as_ref(), row))
        .collect::<Option<Vec<_>>>()?;
    Some(Anchor {
        key: key_value(batch.column(key).as_ref(), row)?,
        tie,
    })
}

/// Integer tie-break value at `row`, from the BIGINT / UBIGINT columns DuckDB returns
/// for row numbers and file positions.
fn integer(array: &dyn Array, row: usize) -> Option<i64> {
    if array.is_null(row) {
        return None;
    }
    match array.data_type() {
        DataType::Int64 => Some(array.as_primitive::<types::Int64Type>().value(row)),
        DataType::UInt64 => {
            i64::try_from(array.as_primitive::<types::UInt64Type>().value(row)).ok()
        }
        DataType::Int32 => Some(i64::from(
            array.as_primitive::<types::Int32Type>().value(row),
        )),
        _ => None,
    }
}

/// Sort key at `row` as a bind value DuckDB converts to the sort column's own type
/// without changing its order: booleans, integers, floats (NaN included), text,
/// dates and time-zone-less microsecond timestamps. NULL becomes `Value::Null`.
/// Other types (decimals, nested values, binary, times, other timestamp units, time
/// zones, dictionaries) return `None`, as does text longer than `MAX_TEXT_BYTES`,
/// so their pages use OFFSET.
fn key_value(array: &dyn Array, row: usize) -> Option<Value> {
    if array.is_null(row) || array.data_type().is_null() {
        return Some(Value::Null);
    }
    let text = |text: &str| (text.len() <= MAX_TEXT_BYTES).then(|| Value::Text(text.to_owned()));
    Some(match array.data_type() {
        DataType::Boolean => Value::Boolean(array.as_boolean().value(row)),
        DataType::Int8 => Value::TinyInt(array.as_primitive::<types::Int8Type>().value(row)),
        DataType::Int16 => Value::SmallInt(array.as_primitive::<types::Int16Type>().value(row)),
        DataType::Int32 => Value::Int(array.as_primitive::<types::Int32Type>().value(row)),
        DataType::Int64 => Value::BigInt(array.as_primitive::<types::Int64Type>().value(row)),
        DataType::UInt8 => Value::UTinyInt(array.as_primitive::<types::UInt8Type>().value(row)),
        DataType::UInt16 => Value::USmallInt(array.as_primitive::<types::UInt16Type>().value(row)),
        DataType::UInt32 => Value::UInt(array.as_primitive::<types::UInt32Type>().value(row)),
        DataType::UInt64 => Value::UBigInt(array.as_primitive::<types::UInt64Type>().value(row)),
        DataType::Float32 => Value::Float(array.as_primitive::<types::Float32Type>().value(row)),
        DataType::Float64 => Value::Double(array.as_primitive::<types::Float64Type>().value(row)),
        DataType::Utf8 => text(array.as_string::<i32>().value(row))?,
        DataType::LargeUtf8 => text(array.as_string::<i64>().value(row))?,
        DataType::Utf8View => text(array.as_string_view().value(row))?,
        DataType::Date32 => Value::Date32(array.as_primitive::<types::Date32Type>().value(row)),
        DataType::Timestamp(TimeUnit::Microsecond, None) => Value::Timestamp(
            duckdb::types::TimeUnit::Microsecond,
            array
                .as_primitive::<types::TimestampMicrosecondType>()
                .value(row),
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{ANCHORS_PER_VIEW, Anchors, MAX_TEXT_BYTES, VIEWS, key_value};
    use crate::{BrowseQuery, Sort, duckdb::sql::Anchor};
    use arrow_array::{ArrayRef, Decimal128Array, StringArray};
    use duckdb::types::Value;
    use std::sync::Arc;

    /// An anchor whose key is the integer `key` and whose tie-break is `[key]`.
    fn anchor(key: i64) -> Anchor {
        Anchor {
            key: Value::BigInt(key),
            tie: vec![key],
        }
    }

    /// A sorted query on source `source` starting at `offset`.
    fn sorted(source: usize, offset: usize) -> BrowseQuery {
        BrowseQuery {
            source,
            sort: Some(Sort {
                column: 0,
                descending: false,
            }),
            limit: Some(10),
            offset,
            ..BrowseQuery::default()
        }
    }

    /// The nearest anchor at or before the offset of the same view is found; other
    /// views, unsorted queries and the first page find none.
    #[test]
    fn nearest_anchor_before_the_offset_of_the_same_view() {
        let anchors = Anchors::default();
        anchors.record(&sorted(0, 0), vec![(0, anchor(0)), (9, anchor(9))]);
        anchors.record(&sorted(0, 10), vec![(10, anchor(10)), (19, anchor(19))]);
        assert_eq!(anchors.nearest(&sorted(0, 20)), Some((19, anchor(19))));
        assert_eq!(anchors.nearest(&sorted(0, 19)), Some((19, anchor(19))));
        assert_eq!(anchors.nearest(&sorted(0, 18)), Some((10, anchor(10))));
        assert_eq!(anchors.nearest(&sorted(0, 0)), None);
        assert_eq!(anchors.nearest(&sorted(1, 20)), None);
        let filtered = BrowseQuery {
            search: "x".into(),
            ..sorted(0, 20)
        };
        assert_eq!(anchors.nearest(&filtered), None);
        let unsorted = BrowseQuery {
            sort: None,
            ..sorted(0, 20)
        };
        assert_eq!(anchors.nearest(&unsorted), None);
    }

    /// Views and anchors stay within their bounds, dropping the least recently used
    /// view and the earliest positions.
    #[test]
    fn cache_is_bounded() {
        let anchors = Anchors::default();
        for source in 0..=VIEWS {
            anchors.record(&sorted(source, 0), vec![(5, anchor(5))]);
        }
        assert_eq!(anchors.nearest(&sorted(0, 10)), None);
        assert!(anchors.nearest(&sorted(VIEWS, 10)).is_some());
        let many = (0..ANCHORS_PER_VIEW + 10)
            .map(|position| (position, anchor(position as i64)))
            .collect();
        anchors.record(&sorted(0, 0), many);
        assert_eq!(anchors.nearest(&sorted(0, 5)), None);
        assert_eq!(anchors.nearest(&sorted(0, 11)), Some((11, anchor(11))));
    }

    /// Keys bind as typed values; long text and unsupported types are not anchors.
    #[test]
    fn keys_bind_only_when_exact() {
        let text: ArrayRef = Arc::new(StringArray::from(vec![
            Some("a".to_owned()),
            None,
            Some("x".repeat(MAX_TEXT_BYTES + 1)),
        ]));
        assert_eq!(key_value(text.as_ref(), 0), Some(Value::Text("a".into())));
        assert_eq!(key_value(text.as_ref(), 1), Some(Value::Null));
        assert_eq!(key_value(text.as_ref(), 2), None);
        let decimal: ArrayRef = Arc::new(Decimal128Array::from(vec![1_i128]));
        assert_eq!(key_value(decimal.as_ref(), 0), None);
    }
}
