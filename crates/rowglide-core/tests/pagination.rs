use arrow_array::Int64Array;
use duckdb::Connection;
use rowglide_core::BrowseQuery;
use rowglide_core::{Backend, BrowsePage, Cancellation, DuckDbBackend, Preview, Sort};

/// Read the retained first-column Int64 IDs in display order for page assertions.
///
/// Returns an error if a fixture unexpectedly has a different first-column type.
fn ids(preview: &Preview) -> Result<Vec<i64>, Box<dyn std::error::Error>> {
    let mut ids = Vec::new();
    for batch in &preview.batches {
        let column = batch
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .ok_or("Expected integer ID")?;
        ids.extend_from_slice(column.values());
    }
    Ok(ids)
}

/// Exercise Browse pagination against generated CSV and Parquet files.
///
/// Checks limits above 8,192, exact/empty final pages, filtered sort ties without
/// missing/duplicate IDs, backend requests without limits, and range overflow.
#[test]
fn real_files_have_complete_pages_and_stable_sorted_boundaries()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let conn = Connection::open_in_memory()?;
    for format in ["CSV", "PARQUET"] {
        let path = temp.path().join(format!("pages.{}", format.to_lowercase()));
        conn.execute(
            &format!("COPY (SELECT i AS id, CASE WHEN i % 2 = 0 THEN 'London' ELSE 'Tokyo' END AS city FROM range(20000) t(i)) TO ? (FORMAT {format})"),
            [path.to_string_lossy().as_ref()],
        )?;
        let backend = DuckDbBackend::default();
        let source = backend.open(&path, Cancellation::default())?;
        let query = BrowseQuery {
            source: source.id,
            ..BrowseQuery::default()
        };

        // A user limit above 8,192 must be delivered in full.
        for (offset, expected, has_next) in
            [(0, 10000, true), (10000, 10000, false), (20000, 0, false)]
        {
            let page = BrowsePage::new(10000, offset)?.load(
                &backend,
                query.clone(),
                &Cancellation::default(),
            )?;
            assert_eq!(page.preview.rows, expected);
            assert_eq!(page.has_next, has_next);
            assert!(!page.preview.truncated);
            assert_eq!(
                ids(&page.preview)?,
                (offset as i64..(offset + expected) as i64).collect::<Vec<_>>()
            );
            assert_eq!(page.preview.schema.fields().len(), 2);
        }

        // All filtered sort keys tie; the source ordinal prevents duplicates.
        let filtered = BrowseQuery {
            search: "London".into(),
            sort: Some(Sort {
                column: 1,
                descending: true,
            }),
            ..query.clone()
        };
        let mut combined = Vec::new();
        for (offset, expected, has_next) in [(0, 6000, true), (6000, 4000, false)] {
            let page = BrowsePage::new(6000, offset)?.load(
                &backend,
                filtered.clone(),
                &Cancellation::default(),
            )?;
            assert_eq!(page.preview.rows, expected);
            assert_eq!(page.has_next, has_next);
            combined.extend(ids(&page.preview)?);
        }
        assert_eq!(combined, (0..20000).step_by(2).collect::<Vec<_>>());

        // The backend itself also honors explicit limits and unlimited pulls.
        for limit in [Some(12000), None] {
            let mut cursor = backend.query(
                BrowseQuery {
                    limit,
                    ..query.clone()
                }
                .into(),
                Cancellation::default(),
            )?;
            let mut rows = 0;
            while let Some(batch) = cursor.next_batch()? {
                rows += batch.num_rows();
            }
            assert_eq!(rows, limit.unwrap_or(20000));
        }
        assert!(
            backend
                .query(
                    BrowseQuery {
                        limit: Some(usize::MAX),
                        ..query
                    }
                    .into(),
                    Cancellation::default()
                )
                .is_err()
        );
    }
    Ok(())
}

/// Collect sorted Browse pages of `query` with `page_rows` rows each until exhausted.
fn sorted_ids(
    backend: &DuckDbBackend,
    query: &BrowseQuery,
    page_rows: usize,
) -> Result<Vec<i64>, Box<dyn std::error::Error>> {
    let mut combined = Vec::new();
    let mut offset = 0;
    loop {
        let page = BrowsePage::new(page_rows, offset)?.load(
            backend,
            query.clone(),
            &Cancellation::default(),
        )?;
        combined.extend(ids(&page.preview)?);
        if !page.has_next {
            return Ok(combined);
        }
        offset += page_rows;
    }
}

/// Parquet sort ties keep file position across pages, row groups and dataset parts,
/// with and without a column selection, and fall back to scan order when a real
/// column shadows DuckDB's virtual `file_row_number`.
#[test]
fn parquet_sort_ties_follow_file_position() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let dataset = temp.path().join("dataset");
    std::fs::create_dir(&dataset)?;
    let clash = temp.path().join("clash.parquet");
    let conn = Connection::open_in_memory()?;
    // Two parts with several row groups each; ids rise with part and row position.
    for (part, start) in [("part-a.parquet", 0), ("part-b.parquet", 3000)] {
        conn.execute(
            &format!(
                "COPY (SELECT i AS id, i % 3 AS k, 'pad' AS pad FROM range({start}, {start} + 3000) t(i))
                 TO ? (FORMAT parquet, ROW_GROUP_SIZE 1000)"
            ),
            [dataset.join(part).to_string_lossy().as_ref()],
        )?;
    }
    // Decreasing values: using this real column as the tie-break would reverse ties.
    conn.execute(
        "COPY (SELECT i AS id, i % 3 AS k, 6000 - i AS File_Row_Number FROM range(6000) t(i))
         TO ? (FORMAT parquet, ROW_GROUP_SIZE 1000)",
        [clash.to_string_lossy().as_ref()],
    )?;
    let backend = DuckDbBackend::default();
    let sources = [
        backend.open(&dataset, Cancellation::default())?,
        backend.open(&clash, Cancellation::default())?,
    ];
    for source in &sources {
        for descending in [false, true] {
            let query = BrowseQuery {
                source: source.id,
                sort: Some(Sort {
                    column: 1,
                    descending,
                }),
                ..BrowseQuery::default()
            };
            let mut expected = (0..6000).collect::<Vec<i64>>();
            expected.sort_by_key(|id| if descending { -(id % 3) } else { id % 3 });
            assert_eq!(
                sorted_ids(&backend, &query, 700)?,
                expected,
                "{}",
                source.name
            );
        }
    }

    // A column selection keeps the projection and the file-position tie-break.
    let projected = backend.open_columns(
        &dataset,
        vec!["id".into(), "k".into()],
        Cancellation::default(),
    )?;
    let query = BrowseQuery {
        source: projected.id,
        schema_revision: projected.schema_revision,
        sort: Some(Sort {
            column: 1,
            descending: false,
        }),
        ..BrowseQuery::default()
    };
    let page = BrowsePage::new(10, 0)?.load(&backend, query.clone(), &Cancellation::default())?;
    assert_eq!(page.preview.schema.fields().len(), 2);
    let mut expected = (0..6000).collect::<Vec<i64>>();
    expected.sort_by_key(|id| id % 3);
    assert_eq!(sorted_ids(&backend, &query, 700)?, expected);
    Ok(())
}

/// A wide page larger than the former 16 MiB page and batch caps loads in full.
///
/// 1,500 BIGINT columns make each 2,048-row engine batch about 24 MiB, so both the
/// removed transport cap and the removed page cap would have rejected this page.
#[test]
fn wide_pages_past_sixteen_mebibytes_load() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("wide.parquet");
    let columns = (1..1500)
        .map(|i| format!("range + {i} AS c{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    Connection::open_in_memory()?.execute(
        &format!("COPY (SELECT range AS id, {columns} FROM range(3000)) TO ? (FORMAT parquet)"),
        [path.to_string_lossy().as_ref()],
    )?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let page = BrowsePage::new(2500, 0)?.load(
        &backend,
        BrowseQuery {
            source: source.id,
            ..BrowseQuery::default()
        },
        &Cancellation::default(),
    )?;
    assert_eq!(page.preview.rows, 2500);
    assert!(page.has_next);
    assert_eq!(page.preview.schema.fields().len(), 1500);
    let bytes: usize = page
        .preview
        .batches
        .iter()
        .map(|batch| batch.get_array_memory_size())
        .sum();
    assert!(bytes > 16 << 20, "{bytes}");
    assert_eq!(ids(&page.preview)?, (0..2500).collect::<Vec<_>>());
    Ok(())
}
