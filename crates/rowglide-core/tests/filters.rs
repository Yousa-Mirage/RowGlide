//! Typed predicate execution against real Parquet, including exact values and SQL isolation.

use arrow_array::{Array, UInt64Array};
use rowglide_core::BrowseQuery;
use rowglide_core::{
    Backend, BrowsePage, Cancellation, CompareOp, DuckDbBackend, FilterCondition, FilterError,
    FilterGroup, FilterValue, Query, QueryError,
};
use std::{error::Error, path::Path};

/// Create a typed Parquet fixture with null/empty text and exact numeric/temporal columns.
fn fixture(path: &Path) -> Result<(), Box<dyn Error>> {
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch("COPY (SELECT * FROM (VALUES
      (1::UBIGINT, 'London', 'X_100%', 100.01::DECIMAL(38,2), DATE '2026-01-01', TIMESTAMP_NS '2026-01-01 01:02:03.123456789', true),
      (18446744073709551615::UBIGINT, 'LONDON', '', 100000000000000000000000000000000000.02::DECIMAL(38,2), DATE '2026-02-01', TIMESTAMP_NS '2026-01-01 01:02:03.123456790', false),
      (3::UBIGINT, 'Paris', NULL, 1::DECIMAL(38,2), DATE '2025-01-01', TIMESTAMP_NS '2025-01-01 00:00:00', NULL)
    ) t(id, city, note, amount, created, ts, active)) TO (getvariable('output')) (FORMAT PARQUET)")?;
    Ok(())
}

/// Execute a Browse request and return source IDs without relying on formatting.
fn ids(backend: &dyn Backend, query: BrowseQuery) -> Result<Vec<u64>, Box<dyn Error>> {
    let page = BrowsePage::new(query.limit.unwrap_or(100), query.offset)?.load(
        backend,
        query,
        &Cancellation::default(),
    )?;
    let mut ids = Vec::new();
    for batch in page.preview.batches {
        let values = batch
            .column(0)
            .as_any()
            .downcast_ref::<UInt64Array>()
            .ok_or("Expected UInt64")?;
        ids.extend((0..values.len()).map(|row| values.value(row)));
    }
    Ok(ids)
}

/// Build a comparison in source-schema coordinates.
fn compare(column: usize, op: CompareOp, value: FilterValue) -> FilterCondition {
    FilterCondition::Compare { column, op, value }
}

/// Bound predicates preserve exact decimals, UInt64, nanoseconds, nulls and text literal semantics.
#[test]
fn exact_types_and_nulls() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("typed.parquet");
    fixture(&path)?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    for (condition, expected) in [
        (
            compare(0, CompareOp::Equals, FilterValue::Unsigned(u64::MAX)),
            vec![u64::MAX],
        ),
        (
            compare(1, CompareOp::Contains, FilterValue::Text("london".into())),
            vec![1, u64::MAX],
        ),
        (
            compare(1, CompareOp::Equals, FilterValue::Text("London".into())),
            vec![1],
        ),
        (
            compare(2, CompareOp::Contains, FilterValue::Text("_100%".into())),
            vec![1],
        ),
        (
            compare(2, CompareOp::Equals, FilterValue::Text("".into())),
            vec![u64::MAX],
        ),
        (
            compare(2, CompareOp::NotEquals, FilterValue::Text("".into())),
            vec![1],
        ),
        (
            FilterCondition::IsNull {
                column: 2,
                negated: false,
            },
            vec![3],
        ),
        (
            FilterCondition::IsNull {
                column: 2,
                negated: true,
            },
            vec![1, u64::MAX],
        ),
        (
            compare(
                3,
                CompareOp::Equals,
                FilterValue::Decimal("100000000000000000000000000000000000.02".into()),
            ),
            vec![u64::MAX],
        ),
        (
            compare(
                4,
                CompareOp::GreaterThanOrEqual,
                FilterValue::Date("2026-02-01".into()),
            ),
            vec![u64::MAX],
        ),
        (
            compare(
                5,
                CompareOp::Equals,
                FilterValue::Timestamp("2026-01-01T01:02:03.123456789".into()),
            ),
            vec![1],
        ),
        (
            compare(6, CompareOp::Equals, FilterValue::Boolean(false)),
            vec![u64::MAX],
        ),
    ] {
        assert_eq!(
            ids(
                &backend,
                BrowseQuery {
                    source: source.id,
                    filters: vec![condition.clone().into()],
                    ..BrowseQuery::default()
                }
            )?,
            expected,
            "{condition:?}"
        );
    }
    Ok(())
}

/// Parentheses, ordered binds and pagination preserve AND semantics; explicit SQL ignores Browse.
#[test]
fn predicates_precede_paging_and_sql_is_independent() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("typed.parquet");
    fixture(&path)?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let query = BrowseQuery {
        source: source.id,
        search: " London ".into(),
        filters: vec![compare(6, CompareOp::Equals, FilterValue::Boolean(false)).into()],
        limit: Some(1),
        ..BrowseQuery::default()
    };
    assert_eq!(ids(&backend, query.clone())?, vec![u64::MAX]);
    assert!(ids(&backend, BrowseQuery { offset: 1, ..query })?.is_empty());
    let cursor = backend.query(
        Query::sql(source.id, "SELECT * FROM current_file"),
        Cancellation::default(),
    )?;
    assert_eq!(
        rowglide_core::Preview::collect(cursor, &Cancellation::default())?.rows,
        3
    );
    Ok(())
}

/// A numeric-only source reports an explicit Quick Search capability error.
#[test]
fn no_text_columns() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("number.csv");
    std::fs::write(&path, "number\n1\n2\n")?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    assert!(matches!(
        backend.query(
            BrowseQuery {
                source: source.id,
                search: "1".into(),
                ..BrowseQuery::default()
            }
            .into(),
            Cancellation::default()
        ),
        Err(QueryError::Filter(FilterError::NoTextColumns))
    ));
    Ok(())
}

/// Quotes in identifiers and SQL-shaped values stay literal; temporal binds preserve UTC instants.
#[test]
fn hostile_identifiers_and_zoned_time() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("quoted.parquet");
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch("COPY (SELECT 1::UBIGINT AS id, 'x'' OR true --' AS \"a\"\"b\", TIMESTAMPTZ '2026-01-01 00:00:00.123456+00' AS moment) TO (getvariable('output')) (FORMAT PARQUET)")?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let query = BrowseQuery {
        source: source.id,
        filters: vec![
            compare(
                1,
                CompareOp::Equals,
                FilterValue::Text("x' OR true --".into()),
            )
            .into(),
            compare(
                2,
                CompareOp::Equals,
                FilterValue::Timestamp("2026-01-01T08:00:00.123456+08:00".into()),
            )
            .into(),
        ],
        ..BrowseQuery::default()
    };
    assert_eq!(ids(&backend, query.clone())?, vec![1]);
    let mut nonmatch = query.clone();
    nonmatch.filters[0] = compare(
        1,
        CompareOp::Equals,
        FilterValue::Text("' OR 1=1 --".into()),
    )
    .into();
    assert!(ids(&backend, nonmatch)?.is_empty());
    let mut lossy = query;
    lossy.filters[1] = compare(
        2,
        CompareOp::Equals,
        FilterValue::Timestamp("2026-01-01T00:00:00.123456789Z".into()),
    )
    .into();
    assert!(matches!(
        backend.query(lossy.into(), Cancellation::default()),
        Err(QueryError::Filter(_))
    ));
    Ok(())
}

/// Empty Parquet files retain their source schema and validate predicates before scanning.
#[test]
fn empty_source_still_validates_filters() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("empty.parquet");
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch("COPY (SELECT 1::UBIGINT AS id, 'x' AS text WHERE false) TO (getvariable('output')) (FORMAT PARQUET)")?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    assert_eq!(source.schema.fields().len(), 2);
    assert!(
        ids(
            &backend,
            BrowseQuery {
                source: source.id,
                filters: vec![
                    compare(1, CompareOp::Equals, FilterValue::Text(String::new())).into()
                ],
                ..BrowseQuery::default()
            }
        )?
        .is_empty()
    );
    assert!(matches!(
        backend.query(
            BrowseQuery {
                source: source.id,
                filters: vec![
                    FilterCondition::IsNull {
                        column: 2,
                        negated: false
                    }
                    .into()
                ],
                ..BrowseQuery::default()
            }
            .into(),
            Cancellation::default()
        ),
        Err(QueryError::Filter(_))
    ));
    Ok(())
}

/// A sparse predicate is evaluated across the whole Mock source before sorting and paging.
#[test]
fn mock_global_predicates_and_sql_isolation() -> Result<(), Box<dyn Error>> {
    use arrow_array::Int64Array;
    use rowglide_core::{MockBackend, Preview, Sort};
    let query = BrowseQuery {
        filters: vec![compare(0, CompareOp::GreaterThan, FilterValue::Integer(49000)).into()],
        sort: Some(Sort {
            column: 0,
            descending: true,
        }),
        limit: Some(2),
        offset: 3,
        ..BrowseQuery::default()
    };
    let cancel = Cancellation::default();
    let preview = Preview::collect(MockBackend.query(query.into(), cancel.clone())?, &cancel)?;
    let ids = preview.batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .ok_or("Expected signed IDs")?;
    assert_eq!(ids.values().as_ref(), &[59997, 59996]);
    let preview = Preview::collect(
        MockBackend.query(
            Query::sql(0, "SELECT * FROM current_file LIMIT 100;"),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    assert_eq!(preview.rows, 100);
    cancel.cancel();
    assert!(matches!(
        MockBackend.query(Query::default(), cancel),
        Err(QueryError::Cancelled)
    ));
    Ok(())
}

/// Sparse matches near a large source's end are selected before a small page is materialized.
#[test]
fn sparse_source_filtering_and_cancellation() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("sparse.parquet");
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch("COPY (SELECT i::UBIGINT AS id, 'value-' || i::VARCHAR AS text FROM range(200000) t(i)) TO (getvariable('output')) (FORMAT PARQUET)")?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let query = BrowseQuery {
        source: source.id,
        filters: vec![compare(0, CompareOp::GreaterThan, FilterValue::Unsigned(199990)).into()],
        sort: Some(rowglide_core::Sort {
            column: 0,
            descending: true,
        }),
        limit: Some(2),
        offset: 3,
        ..BrowseQuery::default()
    };
    assert_eq!(ids(&backend, query.clone())?, vec![199996, 199995]);
    let cancel = Cancellation::default();
    let mut cursor = backend.query(query.into(), cancel.clone())?;
    cancel.cancel();
    assert!(matches!(cursor.next_batch(), Err(QueryError::Cancelled)));
    Ok(())
}

/// Temporal literals read from real Parquet name whole periods: dates, months and
/// minutes on timestamps, UTC offsets on TIMESTAMPTZ, and times of day on TIME and on
/// TIMETZ (stored as UTC in Parquet).
#[test]
fn temporal_periods_on_parquet() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("temporal.parquet");
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch("COPY (SELECT * FROM (VALUES
      (1::UBIGINT, TIMESTAMP '2024-01-31 00:00:00', TIMESTAMPTZ '2024-01-31 16:00:00+00', TIME '09:30:00', TIMETZ '09:30:00+00'),
      (2::UBIGINT, TIMESTAMP '2024-01-31 23:59:59.999999', TIMESTAMPTZ '2024-01-31 15:59:59+00', TIME '09:30:59.5', TIMETZ '09:31:00+00'),
      (3::UBIGINT, TIMESTAMP '2024-02-01 00:00:00', TIMESTAMPTZ '2024-02-01 00:00:00+00', TIME '09:31:00', TIMETZ '17:30:00+00'),
      (4::UBIGINT, NULL::TIMESTAMP, NULL::TIMESTAMPTZ, NULL::TIME, NULL::TIMETZ)
    ) t(id, ts, tz, clock, clock_tz)) TO (getvariable('output')) (FORMAT PARQUET)")?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let value = |column: usize, text: &str| {
        rowglide_core::parse_filter_value(source.schema.field(column).data_type(), text)
    };
    for (column, op, text, expected) in [
        (1, CompareOp::Equals, "2024-01-31", vec![1, 2]),
        (1, CompareOp::LessThanOrEqual, "2024-01-31", vec![1, 2]),
        (1, CompareOp::GreaterThan, "2024-01-31", vec![3]),
        (1, CompareOp::Equals, "2024-01", vec![1, 2]),
        (1, CompareOp::NotEquals, "2024-02", vec![1, 2]),
        (1, CompareOp::Equals, "2024-01-31 23:59", vec![2]),
        (1, CompareOp::Equals, "2024-01-31T00:00:00", vec![1]),
        // UTC by default, like the table; an explicit offset converts.
        (2, CompareOp::Equals, "2024-01-31", vec![1, 2]),
        (2, CompareOp::Equals, "2024-02-01 00:00+08:00", vec![1]),
        (2, CompareOp::GreaterThanOrEqual, "2024-02-01", vec![3]),
        (3, CompareOp::Equals, "09:30", vec![1, 2]),
        (3, CompareOp::GreaterThan, "09:30", vec![3]),
        (3, CompareOp::Equals, "09:30:59.5", vec![2]),
        (4, CompareOp::LessThanOrEqual, "09:31", vec![1, 2]),
        (4, CompareOp::Equals, "17:30", vec![3]),
    ] {
        let query = BrowseQuery {
            source: source.id,
            filters: vec![compare(column, op, value(column, text)?).into()],
            ..BrowseQuery::default()
        };
        assert_eq!(
            ids(&backend, query)?,
            expected,
            "column {column} {op:?} {text}"
        );
    }
    Ok(())
}

/// Columns that DuckDB types as UUID but Arrow shows as text support search and text filters.
#[test]
fn non_varchar_text_columns_are_searchable() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("uuid.parquet");
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch(
        "COPY (SELECT * FROM (VALUES
          (1::UBIGINT, 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'::UUID),
          (2::UBIGINT, 'b1ffcd00-0000-4000-8000-000000000000'::UUID)
        ) t(id, key)) TO (getvariable('output')) (FORMAT PARQUET)",
    )?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let browse = |search: &str, filters: Vec<FilterGroup>| BrowseQuery {
        source: source.id,
        search: search.into(),
        filters,
        ..BrowseQuery::default()
    };
    assert_eq!(ids(&backend, browse("A0EEBC99", vec![]))?, vec![1]);
    for (condition, expected) in [
        (
            compare(1, CompareOp::StartsWith, FilterValue::Text("B1FF".into())),
            vec![2],
        ),
        (
            compare(1, CompareOp::Like, FilterValue::Text("%0a11".into())),
            vec![1],
        ),
        (
            compare(1, CompareOp::Equals, FilterValue::Text("not a uuid".into())),
            vec![],
        ),
    ] {
        assert_eq!(
            ids(&backend, browse("", vec![condition.clone().into()]))?,
            expected,
            "{condition:?}"
        );
    }
    Ok(())
}

/// A literal taken from any scalar cell selects exactly the rows holding that value.
///
/// Neighbouring rows differ by one unit of each column's resolution (a nanosecond, a
/// microsecond, one Float32 step, one decimal digit, trailing whitespace), so a rounded
/// or period literal would select too many rows. Row 4 repeats row 1 and row 3 is null.
#[test]
fn cell_values_filter_exactly() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("cells.parquet");
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch(
        "COPY (SELECT * FROM (VALUES
          (1::UBIGINT, 'a', 0.1::FLOAT, 0.1::DOUBLE, 1.001::DECIMAL(10,3), DATE '2026-01-01',
           TIMESTAMP_S '2026-01-01 00:00:01', TIMESTAMP_MS '2026-01-01 00:00:00.001',
           TIMESTAMP '2026-01-01 00:00:00.000001', TIMESTAMP_NS '2026-01-01 00:00:00.000000001',
           TIMESTAMPTZ '2026-01-01 00:00:00.000001+00', TIME '00:00:00.000001', true, -1::TINYINT),
          (2::UBIGINT, 'a ', 0.10000001::FLOAT, 0.30000000000000004::DOUBLE, 1.002::DECIMAL(10,3), DATE '2026-01-02',
           TIMESTAMP_S '2026-01-01 00:00:02', TIMESTAMP_MS '2026-01-01 00:00:00.002',
           TIMESTAMP '2026-01-01 00:00:00.000002', TIMESTAMP_NS '2026-01-01 00:00:00.000000002',
           TIMESTAMPTZ '2026-01-01 00:00:00.000002+00', TIME '00:00:00.000002', false, 127::TINYINT),
          (3::UBIGINT, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
          (4::UBIGINT, 'a', 0.1::FLOAT, 0.1::DOUBLE, 1.001::DECIMAL(10,3), DATE '2026-01-01',
           TIMESTAMP_S '2026-01-01 00:00:01', TIMESTAMP_MS '2026-01-01 00:00:00.001',
           TIMESTAMP '2026-01-01 00:00:00.000001', TIMESTAMP_NS '2026-01-01 00:00:00.000000001',
           TIMESTAMPTZ '2026-01-01 00:00:00.000001+00', TIME '00:00:00.000001', true, -1::TINYINT)
        ) t(id, text, single, double, amount, day, ts_s, ts_ms, ts_us, ts_ns, moment, clock, flag, small))
        TO (getvariable('output')) (FORMAT PARQUET)",
    )?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let page = BrowsePage::new(100, 0)?.load(
        &backend,
        BrowseQuery {
            source: source.id,
            ..BrowseQuery::default()
        },
        &Cancellation::default(),
    )?;
    let batch = page.preview.batches.first().ok_or("Expected one batch")?;
    let rows = batch.num_rows();
    let fields = source.schema.fields();
    for column in 1..fields.len() {
        let data_type = fields[column].data_type();
        let values = (0..rows)
            .map(|row| rowglide_core::cell_filter_value(data_type, batch.column(column), row))
            .collect::<Result<Vec<_>, _>>()?;
        for (row, value) in values.iter().enumerate() {
            let condition = match value {
                Some(value) => compare(column, CompareOp::Equals, value.clone()),
                None => FilterCondition::IsNull {
                    column,
                    negated: false,
                },
            };
            let expected = values
                .iter()
                .enumerate()
                .filter(|(_, other)| *other == value)
                .map(|(other, _)| other as u64 + 1)
                .collect::<Vec<_>>();
            assert!(expected.contains(&(row as u64 + 1)));
            let query = BrowseQuery {
                source: source.id,
                filters: vec![condition.clone().into()],
                ..BrowseQuery::default()
            };
            assert_eq!(
                ids(&backend, query)?,
                expected,
                "{}: {condition:?}",
                fields[column].name()
            );
        }
        assert_eq!(values[0], values[3], "{}", fields[column].name());
        assert_ne!(values[0], values[1], "{}", fields[column].name());
    }
    Ok(())
}

/// Alternatives match when any of them does, groups must all match, and null cells follow
/// SQL: they satisfy only an explicit null test. Works with search, sorting and temporal
/// periods, and the bind values stay in order.
#[test]
fn groups_combine_alternatives_with_or() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("groups.parquet");
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch(
        "COPY (SELECT * FROM (VALUES
          (1::UBIGINT, 1990, 'Austria', DATE '1990-05-01'),
          (2::UBIGINT, 1999, 'Brazil', DATE '1999-05-01'),
          (3::UBIGINT, 2010, 'Chile', DATE '2010-05-01'),
          (4::UBIGINT, 2021, 'Brazil', DATE '2021-05-01'),
          (5::UBIGINT, NULL, NULL, NULL)
        ) t(id, year, country, day)) TO (getvariable('output')) (FORMAT PARQUET)",
    )?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let year = |op, value| compare(1, op, FilterValue::Integer(value));
    let country = |text: &str| compare(2, CompareOp::Contains, FilterValue::Text(text.into()));
    let null = |column| FilterCondition::IsNull {
        column,
        negated: false,
    };
    let outside =
        FilterGroup::from(year(CompareOp::LessThan, 1999)).or(year(CompareOp::GreaterThan, 2020));
    for (case, (search, filters, expected)) in [
        ("", vec![outside.clone()], vec![1, 4]),
        (
            "",
            vec![
                year(CompareOp::GreaterThanOrEqual, 1999).into(),
                year(CompareOp::LessThanOrEqual, 2020).into(),
            ],
            vec![2, 3],
        ),
        (
            "",
            vec![FilterGroup::from(country("aus")).or(country("chi"))],
            vec![1, 3],
        ),
        (
            "",
            vec![FilterGroup::from(country("chile")).or(null(2))],
            vec![3, 5],
        ),
        (
            "",
            vec![FilterGroup::from(country("chile")).or(year(CompareOp::GreaterThan, 2020))],
            vec![3, 4],
        ),
        ("brazil", vec![outside.clone()], vec![4]),
        (
            "",
            vec![
                outside,
                FilterGroup::from(country("bra")).or(country("chi")),
            ],
            vec![4],
        ),
        (
            "",
            vec![
                FilterGroup::from(compare(
                    3,
                    CompareOp::Equals,
                    FilterValue::Date("1999".into()),
                ))
                .or(compare(
                    3,
                    CompareOp::Equals,
                    FilterValue::Date("2021-05".into()),
                )),
            ],
            vec![2, 4],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        for sort in [
            None,
            Some(rowglide_core::Sort {
                column: 0,
                descending: false,
            }),
        ] {
            let query = BrowseQuery {
                source: source.id,
                search: search.into(),
                filters: filters.clone(),
                sort,
                ..BrowseQuery::default()
            };
            assert_eq!(ids(&backend, query)?, expected, "case {case}");
        }
    }
    Ok(())
}

/// A rejected condition is reported by its row number across groups.
#[test]
fn errors_number_conditions_across_groups() {
    use arrow_schema::{DataType, Field, Schema};
    let schema = Schema::new(vec![Field::new("flag", DataType::Boolean, true)]);
    let valid = || compare(0, CompareOp::Equals, FilterValue::Boolean(true));
    let groups = [
        FilterGroup::from(valid()).or(valid()),
        FilterGroup::from(valid()).or(compare(
            0,
            CompareOp::Contains,
            FilterValue::Text("t".into()),
        )),
    ];
    assert_eq!(
        rowglide_core::validate_filters(&schema, &groups),
        Err(FilterError::Condition {
            index: 4,
            source: Box::new(FilterError::Operator),
        })
    );
}
