//! Exporting complete Browse and SQL results to CSV, Parquet and JSON Lines files.

use rowglide_core::{
    Backend, BrowseQuery, Cancellation, CompareOp, DuckDbBackend, ExportFormat, FilterCondition,
    FilterValue, Query, QueryError, Sort,
};
use std::{error::Error, path::Path, thread, time::Duration};

/// Write a Parquet source with ties in the sort key, a null, a nested list and text.
fn fixture(path: &Path) -> Result<(), Box<dyn Error>> {
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE output = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    conn.execute_batch(
        "COPY (SELECT * FROM (VALUES
          (1, 'b', 10, [1, 2]),
          (2, 'a', 20, []),
          (3, 'b', NULL, NULL),
          (4, 'a', 10, [3]),
          (5, 'c, \"quoted\"', 30, [4])
        ) t(id, city, score, tags)) TO (getvariable('output')) (FORMAT PARQUET)",
    )?;
    Ok(())
}

/// Read `path` back with DuckDB's reader for `format` and return `column` as text, in
/// file order.
fn column(path: &Path, format: ExportFormat, column: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let conn = duckdb::Connection::open_in_memory()?;
    conn.execute(
        "SET VARIABLE input = ?",
        [path.to_str().ok_or("Invalid path")?],
    )?;
    let reader = match format {
        ExportFormat::Csv => "read_csv(getvariable('input'), header = true, all_varchar = true)",
        ExportFormat::Parquet => "read_parquet(getvariable('input'))",
        ExportFormat::JsonLines => "read_json(getvariable('input'), format = 'newline_delimited')",
    };
    let mut statement = conn.prepare(&format!(
        "SELECT coalesce(CAST(\"{column}\" AS VARCHAR), 'NULL') FROM {reader}"
    ))?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Names of the entries in `folder`, sorted, to detect leftover temporary files.
fn entries(folder: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let mut names = std::fs::read_dir(folder)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, std::io::Error>>()?;
    names.sort();
    Ok(names)
}

/// Browse export writes every filtered row in sort order, ignoring Limit and Offset,
/// with equal keys in file order, in each of the three formats.
#[test]
fn browse_exports_the_whole_filtered_sorted_view() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let source_path = temp.path().join("source.parquet");
    fixture(&source_path)?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&source_path, Cancellation::default())?;
    let query = Query::Browse(BrowseQuery {
        source: source.id,
        schema_revision: source.schema_revision,
        filters: vec![
            FilterCondition::Compare {
                column: 0,
                op: CompareOp::NotEquals,
                value: FilterValue::Integer(2),
            }
            .into(),
        ],
        sort: Some(Sort {
            column: 2,
            descending: false,
        }),
        limit: Some(1),
        offset: 3,
        ..BrowseQuery::default()
    });
    for format in ExportFormat::ALL {
        let path = temp.path().join(format!("browse.{}", format.extension()));
        let rows = backend.export(query.clone(), &path, format, Cancellation::default())?;
        assert_eq!(rows, 4, "{format:?}");
        // Score 10 ties keep file order (1 before 4); the null score sorts last.
        assert_eq!(
            column(&path, format, "id")?,
            ["1", "4", "5", "3"],
            "{format:?}"
        );
        assert_eq!(
            column(&path, format, "city")?,
            ["b", "a", "c, \"quoted\"", "b"],
            "{format:?}"
        );
    }
    assert_eq!(
        column(
            &temp.path().join("browse.parquet"),
            ExportFormat::Parquet,
            "tags"
        )?,
        ["[1, 2]", "[3]", "[4]", "NULL"]
    );
    assert_eq!(
        column(
            &temp.path().join("browse.jsonl"),
            ExportFormat::JsonLines,
            "tags"
        )?,
        ["[1, 2]", "[3]", "[4]", "NULL"]
    );
    Ok(())
}

/// SQL export reruns the statement, accepting a trailing semicolon and comment and
/// DuckDB statements such as PIVOT; `.gz` destinations are gzip-compressed.
#[test]
fn sql_exports_rerun_the_statement() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let source_path = temp.path().join("source.parquet");
    fixture(&source_path)?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&source_path, Cancellation::default())?;
    let path = temp.path().join("cities.csv.gz");
    let rows = backend.export(
        Query::sql(
            source.id,
            "SELECT city, count(*) AS n FROM current_file GROUP BY city ORDER BY city; -- done",
        ),
        &path,
        ExportFormat::Csv,
        Cancellation::default(),
    )?;
    assert_eq!(rows, 3);
    let mut magic = [0_u8; 2];
    std::io::Read::read_exact(&mut std::fs::File::open(&path)?, &mut magic)?;
    assert_eq!(magic, [0x1f, 0x8b]);
    assert_eq!(column(&path, ExportFormat::Csv, "n")?, ["2", "2", "1"]);
    let pivot = temp.path().join("pivot.parquet");
    backend.export(
        Query::sql(
            source.id,
            "PIVOT (SELECT city, score FROM current_file WHERE city <> 'c, \"quoted\"') ON city USING sum(score)",
        ),
        &pivot,
        ExportFormat::Parquet,
        Cancellation::default(),
    )?;
    let sums = column(&pivot, ExportFormat::Parquet, "a")?;
    assert_eq!(
        sums.iter()
            .map(|sum| sum.parse::<f64>())
            .collect::<Result<Vec<_>, _>>()?,
        [30.0]
    );
    Ok(())
}

/// An export replaces an existing destination only on success: a failing statement,
/// an invalid one and a cancelled export leave it untouched and leave no partial file,
/// and the source file itself is never a valid destination.
#[test]
fn failures_keep_the_destination_and_clean_up() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let source_path = temp.path().join("source.parquet");
    fixture(&source_path)?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&source_path, Cancellation::default())?;
    let path = temp.path().join("out.csv");
    std::fs::write(&path, "previous")?;
    let failing = backend.export(
        Query::sql(source.id, "SELECT error('boom') FROM current_file"),
        &path,
        ExportFormat::Csv,
        Cancellation::default(),
    );
    assert!(matches!(failing, Err(QueryError::Engine(_))), "{failing:?}");
    let escaping = backend.export(
        Query::sql(source.id, "SELECT 1) TO 'elsewhere.csv' (FORMAT csv"),
        &path,
        ExportFormat::Csv,
        Cancellation::default(),
    );
    assert!(
        matches!(escaping, Err(QueryError::Request(_))),
        "{escaping:?}"
    );
    // An escaped quote in an E-string cannot hide the closing parenthesis either.
    let escaped = backend.export(
        Query::sql(
            source.id,
            r"SELECT E'\'' ) TO 'elsewhere.csv' (FORMAT csv); COPY (SELECT 1 --'",
        ),
        &path,
        ExportFormat::Csv,
        Cancellation::default(),
    );
    assert!(
        matches!(escaped, Err(QueryError::Request(_))),
        "{escaped:?}"
    );
    let cancel = Cancellation::default();
    let stopper = cancel.clone();
    let worker = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        stopper.cancel();
    });
    let cancelled = backend.export(
        Query::sql(
            source.id,
            "SELECT a.range * b.range AS x FROM range(100000) a, range(100000) b",
        ),
        &path,
        ExportFormat::Parquet,
        cancel,
    );
    worker.join().map_err(|_| "Cancelling thread panicked")?;
    assert!(
        matches!(cancelled, Err(QueryError::Cancelled)),
        "{cancelled:?}"
    );
    assert_eq!(std::fs::read_to_string(&path)?, "previous");
    assert_eq!(entries(temp.path())?, ["out.csv", "source.parquet"]);
    let source_bytes = std::fs::read(&source_path)?;
    let overwrite = backend.export(
        Query::sql(source.id, "SELECT id FROM current_file"),
        &temp.path().join(".").join("source.parquet"),
        ExportFormat::Parquet,
        Cancellation::default(),
    );
    assert!(
        matches!(
            overwrite,
            Err(QueryError::Request(
                rowglide_core::RequestError::ExportOverwritesSource
            ))
        ),
        "{overwrite:?}"
    );
    assert_eq!(std::fs::read(&source_path)?, source_bytes);
    let rows = backend.export(
        Query::sql(source.id, "SELECT id FROM current_file"),
        &path,
        ExportFormat::Csv,
        Cancellation::default(),
    )?;
    assert_eq!(rows, 5);
    assert_eq!(column(&path, ExportFormat::Csv, "id")?.len(), 5);
    assert_eq!(entries(temp.path())?, ["out.csv", "source.parquet"]);
    Ok(())
}

/// Sorted exports of text sources keep scan order among equal keys, like Browse pages.
#[test]
fn csv_source_sorts_ties_in_scan_order() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let source_path = temp.path().join("source.csv");
    std::fs::write(&source_path, "id,key\n1,2\n2,1\n3,2\n4,1\n5,2\n")?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&source_path, Cancellation::default())?;
    let path = temp.path().join("sorted.jsonl");
    backend.export(
        Query::Browse(BrowseQuery {
            source: source.id,
            schema_revision: source.schema_revision,
            sort: Some(Sort {
                column: 1,
                descending: true,
            }),
            ..BrowseQuery::default()
        }),
        &path,
        ExportFormat::JsonLines,
        Cancellation::default(),
    )?;
    assert_eq!(
        column(&path, ExportFormat::JsonLines, "id")?,
        ["1", "3", "5", "2", "4"]
    );
    Ok(())
}

/// Exports of a dataset folder must go outside it: a file inside would change the
/// dataset. The refusal leaves the folder untouched and the source still current.
#[test]
fn dataset_exports_stay_outside_the_folder() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let dataset = temp.path().join("dataset");
    std::fs::create_dir_all(dataset.join("year=2025"))?;
    std::fs::create_dir_all(dataset.join("year=2026"))?;
    fixture(&dataset.join("year=2025").join("part-0.parquet"))?;
    fixture(&dataset.join("year=2026").join("part-1.parquet"))?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&dataset, Cancellation::default())?;
    let query = Query::sql(source.id, "SELECT id FROM current_file");
    for inside in [
        dataset.join("subset.csv"),
        dataset.join("year=2026").join("subset.parquet"),
    ] {
        let refused = backend.export(
            query.clone(),
            &inside,
            ExportFormat::Csv,
            Cancellation::default(),
        );
        assert!(
            matches!(
                refused,
                Err(QueryError::Request(
                    rowglide_core::RequestError::ExportIntoDataset
                ))
            ),
            "{refused:?}"
        );
        assert!(!inside.exists());
    }
    assert_eq!(entries(&dataset)?, ["year=2025", "year=2026"]);
    assert_eq!(entries(&dataset.join("year=2026"))?, ["part-1.parquet"]);
    let outside = temp.path().join("subset.csv");
    let rows = backend.export(
        query.clone(),
        &outside,
        ExportFormat::Csv,
        Cancellation::default(),
    )?;
    assert_eq!(rows, 10);
    // The source is unchanged, so queries keep working.
    assert!(!backend.source_changed(source.id)?);
    Ok(())
}
