//! Column statistics over complete Browse and SQL results.

use arrow_array::{
    Array, ArrayRef,
    cast::AsArray,
    types::{Date32Type, Float64Type, Int32Type},
};
use rowglide_core::{
    Backend, Bin, BrowseQuery, Cancellation, ColumnStats, CompareOp, DuckDbBackend,
    FilterCondition, FilterValue, Query, QueryError, Sort,
};
use std::{error::Error, path::Path, thread, time::Duration};

/// Write a Parquet source of 100 rows: `id` 0..99, `city` cycling through three names
/// with every tenth row null, `score` with NaN, infinity and nulls, `day` and `tags`.
fn fixture(path: &Path) -> Result<(), Box<dyn Error>> {
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch(
        "COPY (SELECT
            CAST(range AS INTEGER) AS id,
            CASE WHEN range % 10 = 0 THEN NULL ELSE ['Paris', 'London', 'Tokyo'][range % 3 + 1] END AS city,
            CASE WHEN range = 1 THEN 'nan'::DOUBLE WHEN range = 2 THEN 'inf'::DOUBLE
                 WHEN range % 5 = 0 THEN NULL ELSE range / 4 END AS score,
            DATE '2026-01-01' + CAST(range AS INTEGER) AS day,
            [range % 2] AS tags
          FROM range(100)) TO (getvariable('output')) (FORMAT PARQUET)",
    )?;
    Ok(())
}

/// Open the fixture in a fresh backend and return it with the source ID and revision.
fn open(dir: &Path) -> Result<(DuckDbBackend, usize, u64), Box<dyn Error>> {
    let path = dir.join("source.parquet");
    fixture(&path)?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    Ok((backend, source.id, source.schema_revision))
}

/// Browse statistics of column `column`, with optional filters.
fn browse(
    backend: &DuckDbBackend,
    source: (usize, u64),
    column: usize,
    filters: Vec<FilterCondition>,
) -> Result<ColumnStats, QueryError> {
    backend.column_stats(
        Query::Browse(BrowseQuery {
            source: source.0,
            schema_revision: source.1,
            filters: filters.into_iter().map(Into::into).collect(),
            sort: Some(Sort {
                column: 0,
                descending: true,
            }),
            limit: Some(3),
            offset: 7,
            ..BrowseQuery::default()
        }),
        column,
        Cancellation::default(),
    )
}

/// The texts of the top values, in order.
fn top_texts(stats: &ColumnStats) -> Vec<(String, u64)> {
    stats
        .top
        .iter()
        .map(|top| {
            let text = top
                .value
                .as_string_opt::<i32>()
                .map(|text| text.value(0).to_owned())
                .unwrap_or_default();
            (text, top.count)
        })
        .collect()
}

/// The first value of a one-row Float64 array.
fn float(array: &ArrayRef) -> Option<f64> {
    Some(array.as_primitive_opt::<Float64Type>()?.value(0))
}

/// Integer columns report counts, a typed range and one histogram bin per value when
/// the range is small; filters narrow every figure while sort, Limit and Offset do not.
#[test]
fn browse_integer_column_covers_the_filtered_view() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let (backend, id, revision) = open(temp.path())?;
    let stats = browse(
        &backend,
        (id, revision),
        0,
        vec![FilterCondition::Compare {
            column: 0,
            op: CompareOp::LessThan,
            value: FilterValue::Integer(12),
        }],
    )?;
    assert_eq!((stats.rows, stats.nulls, stats.distinct), (12, 0, 12));
    let (low, high) = stats.range.ok_or("Integer range missing")?;
    assert_eq!(low.as_primitive::<Int32Type>().value(0), 0);
    assert_eq!(high.as_primitive::<Int32Type>().value(0), 11);
    let histogram = stats.histogram.ok_or("Histogram missing")?;
    assert!(histogram.integers);
    assert_eq!(histogram.bins.len(), 12);
    assert!(histogram.bins.iter().all(|bin| bin.count == 1));
    assert_eq!(stats.top.len(), 10);
    // Equal counts list values in ascending order.
    assert_eq!(
        stats
            .top
            .first()
            .map(|top| top.value.as_primitive::<Int32Type>().value(0)),
        Some(0)
    );
    let all = browse(&backend, (id, revision), 0, vec![])?;
    let histogram = all.histogram.ok_or("Histogram missing")?;
    assert_eq!(histogram.bins.len(), 20);
    assert_eq!(
        histogram.bins.first(),
        Some(&Bin {
            start: 0.0,
            end: 4.0,
            count: 5
        })
    );
    assert_eq!(histogram.bins.iter().map(|bin| bin.count).sum::<u64>(), 100);
    Ok(())
}

/// Text columns count nulls and list the most common values; they have no range or
/// histogram.
#[test]
fn text_column_lists_common_values() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let (backend, id, revision) = open(temp.path())?;
    let stats = browse(&backend, (id, revision), 1, vec![])?;
    assert_eq!((stats.rows, stats.nulls, stats.distinct), (100, 10, 3));
    assert!(stats.range.is_none() && stats.histogram.is_none());
    // id % 3 == 0 → Paris (34 rows, 4 of them null), 1 → London (33, 3), 2 → Tokyo (33, 3).
    assert_eq!(
        top_texts(&stats),
        [
            ("London".to_owned(), 30),
            ("Paris".to_owned(), 30),
            ("Tokyo".to_owned(), 30)
        ]
    );
    Ok(())
}

/// Floating columns leave NaN and infinity out of the range and histogram but count
/// them; dates get a typed range without a histogram; lists get top values.
#[test]
fn floats_dates_and_lists() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let (backend, id, revision) = open(temp.path())?;
    let score = browse(&backend, (id, revision), 2, vec![])?;
    assert_eq!((score.rows, score.nulls, score.non_finite), (100, 20, 2));
    let (low, high) = score.range.as_ref().ok_or("Float range missing")?;
    assert_eq!((float(low), float(high)), (Some(0.75), Some(99.0 / 4.0)));
    let histogram = score.histogram.as_ref().ok_or("Histogram missing")?;
    assert!(!histogram.integers);
    assert_eq!(
        histogram.bins.iter().map(|bin| bin.count).sum::<u64>(),
        78,
        "finite values only"
    );
    assert_eq!(histogram.bins.last().map(|bin| bin.end), Some(24.75));
    let day = browse(&backend, (id, revision), 3, vec![])?;
    let (first, last) = day.range.ok_or("Date range missing")?;
    assert_eq!(first.as_primitive::<Date32Type>().value(0), 20_454);
    assert_eq!(last.as_primitive::<Date32Type>().value(0), 20_553);
    assert!(day.histogram.is_none());
    let tags = browse(&backend, (id, revision), 4, vec![])?;
    assert_eq!(tags.distinct, 2);
    assert_eq!(
        tags.top.iter().map(|top| top.count).collect::<Vec<_>>(),
        [50, 50]
    );
    assert!(tags.top.iter().all(|top| top.value.len() == 1));
    Ok(())
}

/// SQL statistics run the statement once and address columns by position, so
/// duplicate names and DuckDB statements such as PIVOT work; cancellation interrupts.
#[test]
fn sql_columns_by_position() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let (backend, id, _) = open(temp.path())?;
    let stats = backend.column_stats(
        Query::sql(
            id,
            "SELECT id AS x, city AS x FROM current_file WHERE id < 20; -- both named x",
        ),
        1,
        Cancellation::default(),
    )?;
    assert_eq!((stats.rows, stats.nulls, stats.distinct), (20, 2, 3));
    let pivot = backend.column_stats(
        Query::sql(
            id,
            "PIVOT (SELECT city FROM current_file) ON city IN ('Paris', 'London') USING count(*)",
        ),
        0,
        Cancellation::default(),
    )?;
    assert_eq!((pivot.rows, pivot.distinct), (1, 1));
    let cancel = Cancellation::default();
    let stopper = cancel.clone();
    let worker = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        stopper.cancel();
    });
    let cancelled = backend.column_stats(
        Query::sql(
            id,
            "SELECT a.range * b.range AS x FROM range(100000) a, range(100000) b",
        ),
        0,
        cancel,
    );
    worker.join().map_err(|_| "Cancelling thread panicked")?;
    assert!(
        matches!(cancelled, Err(QueryError::Cancelled)),
        "{cancelled:?}"
    );
    Ok(())
}
