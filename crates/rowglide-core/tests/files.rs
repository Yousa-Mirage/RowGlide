use arrow_array::{Array, Int64Array};
use duckdb::Connection;
use rowglide_core::BrowseQuery;
use rowglide_core::{
    Backend, Cancellation, DuckDbBackend, FileProblem, Preview, Query, QueryError, Sort,
    SourceFormat, TextEncoding,
};
use std::{
    error::Error,
    fs,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// Verify real CSV registration, duplicate paths, bound filters and global sorting.
///
/// Also checks aggregate SQL, rejection of write/multiple statements and a filter
/// containing SQL-like text that must remain a literal value.
#[test]
fn csv_filters_sorting_sql_and_quoted_paths() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("people's data.csv");
    fs::write(&path, "id,city,amount\n1,London,3\n2,Tokyo,\n3,London,1\n")?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    assert_eq!(source.rows, None);
    assert_eq!(source.format, SourceFormat::Csv);
    assert!(source.parquet.is_none());
    assert_eq!(backend.open(&path, Cancellation::default())?.id, source.id);
    let cancel = Cancellation::default();
    let preview = Preview::collect(
        backend.query(
            Query::Browse(BrowseQuery {
                source: source.id,
                search: "London".into(),
                sort: Some(Sort {
                    column: 2,
                    descending: false,
                }),
                limit: Some(1),
                ..BrowseQuery::default()
            }),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    assert_eq!(preview.rows, 1);
    let id = preview.batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .ok_or("Expected integer ID")?;
    assert_eq!(id.value(0), 3);
    let cancel = Cancellation::default();
    let result = Preview::collect(
        backend.query(
            Query::sql(
                source.id,
                "SELECT city, count(*) AS n FROM current_file GROUP BY city ORDER BY n DESC;",
            ),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    assert_eq!(result.rows, 2);
    for sql in [
        "DELETE FROM current_file",
        "SELECT 1; SELECT 2",
        "COPY current_file TO '/tmp/rowglide-unwanted.csv'",
    ] {
        assert!(
            backend
                .query(Query::sql(source.id, sql), Cancellation::default())
                .is_err()
        );
    }
    let cancel = Cancellation::default();
    let empty = Preview::collect(
        backend.query(
            Query::Browse(BrowseQuery {
                source: source.id,
                search: "' OR true --".into(),
                ..BrowseQuery::default()
            }),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    assert_eq!(empty.rows, 0);
    assert_eq!(empty.schema.fields().len(), 3);
    Ok(())
}

/// Empty and whitespace-only CSV/TSV files fail to open as `FileProblem::EmptyText`
/// instead of opening as one invented `column0`; so does reloading a file emptied
/// since. A header without rows still opens, with no rows.
#[test]
fn empty_text_files_are_rejected_at_open() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let empty = |result: Result<rowglide_core::Source, QueryError>| {
        matches!(
            result,
            Err(QueryError::Unreadable {
                problem: FileProblem::EmptyText,
                ..
            })
        )
    };
    for (name, text) in [
        ("empty.csv", ""),
        ("blank.csv", "\n \r\n\t\n"),
        ("bom.csv", "\u{feff}\n"),
        ("empty.tsv", ""),
    ] {
        let path = temp.path().join(name);
        fs::write(&path, text)?;
        assert!(
            empty(backend.open(&path, Cancellation::default())),
            "{name}"
        );
    }
    let path = temp.path().join("header.csv");
    fs::write(&path, "a,b\n")?;
    let source = backend.open(&path, Cancellation::default())?;
    assert_eq!(source.schema.fields().len(), 2);
    assert_eq!(
        sql_row(&backend, &source, "SELECT count(*) FROM current_file")?,
        ["0"]
    );
    fs::write(&path, "")?;
    assert!(empty(backend.reload(source.id, Cancellation::default())));
    Ok(())
}

/// Fields larger than DuckDB's default 2 MB line limit open, browse and query, in
/// strict files and in padded ones (which read on one thread): the sniff meets the
/// long line and inspection switches to long lines. Ordinary files keep the default.
#[test]
fn fields_past_two_megabytes_are_read() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let field = "y".repeat(2_500_000);
    for (name, text, padded) in [
        ("big.csv", format!("id,doc\n1,\"{field}\"\n2,x\n"), false),
        ("big_short.csv", format!("id,doc\n1,\"{field}\"\n2\n"), true),
    ] {
        let path = temp.path().join(name);
        fs::write(&path, text)?;
        let source = backend.open(&path, Cancellation::default())?;
        assert_eq!(source.null_padding, padded, "{name}");
        assert!(source.long_lines, "{name}");
        assert_eq!(
            sql_row(
                &backend,
                &source,
                "SELECT count(*), max(length(doc)) FROM current_file"
            )?,
            ["2", "2500000"],
            "{name}"
        );
        assert_eq!(browse_lines(&backend, &source, "")?.len(), 2, "{name}");
    }
    let path = temp.path().join("plain.csv");
    fs::write(&path, "id,doc\n1,x\n")?;
    assert!(!backend.open(&path, Cancellation::default())?.long_lines);
    Ok(())
}

/// A line past the default limit after the sniffed rows of a file too large to sniff
/// whole fails scans as `CsvLongLine`; `read_long_lines` rereads the file with the
/// raised limit, keeping its ID, and reloads keep it. Parquet cannot be reread so.
#[test]
fn late_long_lines_are_read_on_request() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let padding = "p".repeat(600);
    let rows = (0..30_000)
        .map(|i| format!("{i},{padding}\n"))
        .collect::<String>();
    let path = temp.path().join("late.csv");
    let long = "y".repeat(2_500_000);
    fs::write(&path, format!("id,doc\n{rows}30000,{long}\n30001,z\n"))?;
    let source = backend.open(&path, Cancellation::default())?;
    assert!(!source.long_lines);
    let error = scan_error(&backend, &path, None)?;
    assert!(
        matches!(
            &error,
            QueryError::Unreadable {
                problem: FileProblem::CsvLongLine { .. },
                ..
            }
        ),
        "{error:?}"
    );
    let long_lines = backend.read_long_lines(source.id, Cancellation::default())?;
    assert_eq!(long_lines.id, source.id);
    assert_eq!(long_lines.schema_revision, source.schema_revision + 1);
    assert!(long_lines.long_lines);
    assert_eq!(
        sql_row(
            &backend,
            &long_lines,
            "SELECT count(*), max(length(doc)) FROM current_file"
        )?,
        ["30002", "2500000"]
    );
    assert!(
        backend
            .reload(source.id, Cancellation::default())?
            .long_lines
    );

    let parquet = temp.path().join("plain.parquet");
    Connection::open_in_memory()?.execute(
        "COPY (SELECT 1 AS id) TO ? (FORMAT parquet)",
        [parquet.to_string_lossy().as_ref()],
    )?;
    let parquet = backend.open(&parquet, Cancellation::default())?;
    assert!(matches!(
        backend.read_long_lines(parquet.id, Cancellation::default()),
        Err(QueryError::Request(
            rowglide_core::RequestError::Unsupported(rowglide_core::Operation::ReadLongLines)
        ))
    ));
    Ok(())
}

/// DuckDB-only syntax runs as written: the validator only tokenizes, so nothing is
/// rejected or rewritten before DuckDB, and trailing semicolons and comments are fine.
#[test]
fn duckdb_sql_syntax_runs_as_written() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("plain.csv");
    fs::write(&path, "a,b\n1,x\n2,y\n")?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    for (sql, expected) in [
        ("SELECT [x * 2 FOR x IN [1, 2]]::VARCHAR", "[2, 4]"),
        ("SELECT 2 ** 3", "8.0"),
        ("SELECT #1 FROM current_file ORDER BY ALL DESC", "2"),
        ("SELECT count(*) FROM current_file USING SAMPLE 1", "1"),
        ("SELECT column_name FROM (DESCRIBE current_file)", "a"),
        ("DESCRIBE current_file", "a"),
        ("SUMMARIZE current_file", "a"),
        ("PIVOT current_file ON b USING sum(a) ORDER BY ALL", "1"),
        (
            "SELECT x, a FROM range(1) t(x) POSITIONAL JOIN current_file",
            "0",
        ),
        ("FROM current_file SELECT b;  -- first row", "x"),
        ("SELECT 'a;b';;", "a;b"),
    ] {
        assert_eq!(sql_row(&backend, &source, sql)?[0], expected, "{sql}");
    }
    Ok(())
}

/// Check typed nested Parquet data and global ordering through the legacy preview.
///
/// Asserts the retained row ceiling and truncation flag; printed elapsed time is
/// an informal debug observation rather than a performance acceptance threshold.
#[test]
fn parquet_nested_preview_is_bounded_and_globally_sorted() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("nested.parquet");
    let conn = Connection::open_in_memory()?;
    conn.execute("COPY (SELECT i AS id, [i, i+1] AS items, {'name': 'hello', 'value': i} AS profile FROM range(50000) t(i)) TO ? (FORMAT PARQUET)", [path.to_string_lossy().as_ref()])?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let cancel = Cancellation::default();
    let started = Instant::now();
    let preview = Preview::collect(
        backend.query(
            Query::Browse(BrowseQuery {
                source: source.id,
                sort: Some(Sort {
                    column: 0,
                    descending: true,
                }),
                ..BrowseQuery::default()
            }),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    eprintln!(
        "50k nested Parquet sorted preview: {:?}, {} retained rows",
        started.elapsed(),
        preview.rows
    );
    assert_eq!(preview.rows, 8192);
    assert!(preview.truncated);
    assert!(matches!(
        preview.schema.field(1).data_type(),
        arrow_schema::DataType::List(_)
    ));
    let ids = preview.batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .ok_or("Expected integer ID")?;
    assert_eq!(ids.value(0), 49999);
    assert!(!ids.is_null(0));
    Ok(())
}

/// Cancel an expensive DuckDB query and verify prompt shutdown plus subsequent recovery.
///
/// A successful query afterward proves that worker cleanup released the shared
/// engine gate instead of leaving later requests blocked.
#[test]
fn cancellation_interrupts_engine_and_releases_worker() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("small.csv");
    fs::write(&path, "id\n1\n")?;
    let backend = Arc::new(DuckDbBackend::default());
    backend.open(&path, Cancellation::default())?;
    let cancel = Cancellation::default();
    let token = cancel.clone();
    let worker_backend = backend.clone();
    let worker = thread::spawn(move || {
        let mut cursor = worker_backend.query(
            Query::sql(
                0,
                "SELECT sum(a.i*b.i) FROM range(100000000) a(i), range(100000000) b(i)",
            ),
            token,
        )?;
        cursor.next_batch()
    });
    thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    cancel.cancel();
    let result = worker.join().map_err(|_| "Query worker panicked")?;
    assert!(matches!(result, Err(QueryError::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(5));
    let cancel = Cancellation::default();
    assert_eq!(
        Preview::collect(backend.query(Query::default(), cancel.clone())?, &cancel)?.rows,
        1
    );
    Ok(())
}

/// Exercise missing/corrupt files, quoted column sorting and empty-result schemas.
///
/// Also verifies null placement after an explicit offset and schema retention for
/// an empty SQL result.
#[test]
fn corrupt_files_empty_results_and_quoted_columns() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let missing = backend
        .open(&temp.path().join("missing.csv"), Cancellation::default())
        .err()
        .ok_or("Missing file unexpectedly opened")?;
    assert!(matches!(
        missing,
        QueryError::Unreadable {
            problem: FileProblem::NotFound,
            ..
        }
    ));
    assert_eq!(
        missing
            .source()
            .and_then(|source| source.downcast_ref::<std::io::Error>())
            .ok_or("Missing I/O error source")?
            .kind(),
        std::io::ErrorKind::NotFound
    );
    let bad = temp.path().join("bad.parquet");
    fs::write(&bad, "not parquet")?;
    let corrupt = backend
        .open(&bad, Cancellation::default())
        .err()
        .ok_or("Corrupt Parquet unexpectedly opened")?;
    assert!(matches!(
        corrupt,
        QueryError::Unreadable {
            problem: FileProblem::NotParquet,
            ..
        }
    ));
    assert!(
        corrupt
            .source()
            .is_some_and(|source| source.is::<duckdb::Error>())
    );
    let path = temp.path().join("quotes.csv");
    fs::write(&path, "\"a\"\"b\",id\nLondon,1\nTokyo,2\n,3\n")?;
    let source = backend.open(&path, Cancellation::default())?;
    // Both parser failures and engine failures retain their causes across the worker channel.
    for (sql, parser_failure) in [
        ("SELECT 'unterminated", true),
        ("SELECT (", false),
        ("SELECT missing_column FROM current_file", false),
    ] {
        let error = backend
            .query(Query::sql(source.id, sql), Cancellation::default())
            .err()
            .ok_or("Invalid query unexpectedly succeeded")?;
        let cause = error.source().ok_or("Query failure lost its source")?;
        if parser_failure {
            assert!(matches!(error, QueryError::Sql(_)));
            assert!(cause.is::<sqlparser::parser::ParserError>());
        } else {
            assert!(matches!(error, QueryError::Engine(_)));
            assert!(cause.is::<duckdb::Error>());
        }
    }
    let cancel = Cancellation::default();
    let preview = Preview::collect(
        backend.query(
            Query::Browse(BrowseQuery {
                source: source.id,
                sort: Some(Sort {
                    column: 0,
                    descending: true,
                }),
                offset: 2,
                ..BrowseQuery::default()
            }),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    assert_eq!(preview.rows, 1);
    assert!(preview.batches[0].column(0).is_null(0));
    let cancel = Cancellation::default();
    let empty = Preview::collect(
        backend.query(
            Query::sql(source.id, "SELECT * FROM current_file WHERE false"),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    assert_eq!(empty.rows, 0);
    assert_eq!(empty.schema.fields().len(), 2);
    Ok(())
}

/// Closing unregisters only that source, preserves owned cursors, and never reuses its ID.
#[test]
fn closing_sources_preserves_other_files_and_allows_reopening() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let first_path = temp.path().join("first.parquet");
    let second_path = temp.path().join("second.parquet");
    let conn = Connection::open_in_memory()?;
    for path in [&first_path, &second_path] {
        conn.execute(
            "COPY (SELECT 42 AS id) TO ? (FORMAT PARQUET)",
            [path.to_string_lossy().as_ref()],
        )?;
    }
    let backend = DuckDbBackend::default();
    let first = backend.open(&first_path, Cancellation::default())?;
    let second = backend.open(&second_path, Cancellation::default())?;
    let cancel = Cancellation::default();
    let cursor = backend.query(
        Query::Browse(BrowseQuery {
            source: first.id,
            ..BrowseQuery::default()
        }),
        cancel.clone(),
    )?;
    backend.close(first.id)?;
    backend.close(first.id)?;
    backend.close(usize::MAX)?;
    assert_eq!(
        backend
            .sources()
            .iter()
            .map(|source| source.id)
            .collect::<Vec<_>>(),
        vec![second.id]
    );
    assert!(
        backend
            .query(
                Query::Browse(BrowseQuery {
                    source: first.id,
                    ..BrowseQuery::default()
                }),
                Cancellation::default()
            )
            .is_err()
    );
    assert_eq!(Preview::collect(cursor, &cancel)?.rows, 1);
    let cancel = Cancellation::default();
    assert_eq!(
        Preview::collect(
            backend.query(
                Query::Browse(BrowseQuery {
                    source: second.id,
                    ..BrowseQuery::default()
                }),
                cancel.clone()
            )?,
            &cancel
        )?
        .rows,
        1
    );
    let reopened = backend.open(&first_path, Cancellation::default())?;
    assert!(reopened.id > second.id);
    assert!(first_path.exists());
    backend.close(second.id)?;
    backend.close(reopened.id)?;
    assert!(backend.sources().is_empty());
    Ok(())
}

/// Column selection works for an unopened file and re-projects an open one in place.
///
/// `columns` lists names without registering; `open_columns` must register a new file
/// (the large-file picker runs before any registration) and keep the ID of an open one.
#[test]
fn column_selection_registers_and_reprojects() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("wide.csv");
    fs::write(&path, "id,city,amount\n1,London,3\n2,Tokyo,4\n")?;
    let backend = DuckDbBackend::default();
    assert_eq!(
        backend.columns(&path, &Cancellation::default())?,
        ["id", "city", "amount"]
    );
    assert!(backend.sources().is_empty());

    let source = backend.open_columns(
        &path,
        vec!["city".into(), "amount".into()],
        Cancellation::default(),
    )?;
    let names = |source: &rowglide_core::Source| {
        source
            .schema
            .fields()
            .iter()
            .map(|field| field.name().clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&source), ["city", "amount"]);
    assert_eq!(source.path.as_deref(), Some(path.canonicalize()?.as_path()));

    let narrowed = backend.open_columns(&path, vec!["id".into()], Cancellation::default())?;
    assert_eq!(narrowed.id, source.id);
    assert_eq!(names(&narrowed), ["id"]);
    assert_eq!(narrowed.schema_revision, source.schema_revision + 1);

    for bad in [
        vec![],
        vec!["id".into(), "id".into()],
        vec!["missing".into()],
    ] {
        assert!(matches!(
            backend.open_columns(&path, bad, Cancellation::default()),
            Err(QueryError::Request(_))
        ));
    }
    Ok(())
}

/// Open `path` and return the classified problem, or `None` when the file opened or
/// failed for an unrecognized reason.
fn problem(backend: &DuckDbBackend, path: &std::path::Path) -> Option<FileProblem> {
    match backend.open(path, Cancellation::default()) {
        Err(QueryError::Unreadable { problem, .. }) => Some(problem),
        _ => None,
    }
}

/// Typical bad files open with a typed cause and keep the engine diagnostic as source.
#[test]
fn bad_files_report_classified_problems() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let good = temp.path().join("good.parquet");
    let encrypted = temp.path().join("encrypted.parquet");
    Connection::open_in_memory()?.execute_batch(&format!(
        "COPY (SELECT range AS id FROM range(100)) TO '{}' (FORMAT parquet);
         PRAGMA add_parquet_key('k', '0123456789112345');
         COPY (SELECT 1 AS id) TO '{}' (FORMAT parquet, ENCRYPTION_CONFIG {{footer_key: 'k'}});",
        good.display(),
        encrypted.display()
    ))?;
    let bytes = fs::read(&good)?;
    let end = bytes.len() - 8;
    let footer = u32::from_le_bytes([bytes[end], bytes[end + 1], bytes[end + 2], bytes[end + 3]]);
    let mut corrupt = bytes.clone();
    corrupt[end - footer as usize..end].fill(0xAB);
    let cases: [(&str, Vec<u8>, FileProblem); 6] = [
        ("empty.parquet", vec![], FileProblem::NotParquet),
        (
            "text.parquet",
            b"not parquet".to_vec(),
            FileProblem::NotParquet,
        ),
        (
            "truncated.parquet",
            bytes[..bytes.len() / 2].to_vec(),
            FileProblem::NotParquet,
        ),
        ("corrupt.parquet", corrupt, FileProblem::CorruptParquet),
        ("binary.csv", bytes, FileProblem::CsvLayout),
        (
            "broken.csv.gz",
            b"\x1f\x8b\x08\x00garbage".to_vec(),
            FileProblem::CorruptCompression,
        ),
    ];
    for (name, data, expected) in cases {
        let path = temp.path().join(name);
        fs::write(&path, data)?;
        assert_eq!(problem(&backend, &path), Some(expected), "{name}");
    }
    assert_eq!(problem(&backend, &encrypted), Some(FileProblem::Encrypted));
    assert_eq!(
        problem(&backend, &temp.path().join("missing.parquet")),
        Some(FileProblem::NotFound)
    );
    let Err(error) = backend.open(&temp.path().join("empty.parquet"), Cancellation::default())
    else {
        return Err("empty Parquet file opened".into());
    };
    let source = error.source().ok_or("missing engine diagnostic")?;
    assert!(source.to_string().contains("too small"));
    Ok(())
}

/// Read every row of `path` through Browse, or run `sql` against it, and return the
/// classified scan failure. Opening must succeed: these files are only damaged in
/// data that inspection does not read.
fn scan_error(
    backend: &DuckDbBackend,
    path: &std::path::Path,
    sql: Option<&str>,
) -> Result<QueryError, Box<dyn Error>> {
    let source = backend.open(path, Cancellation::default())?;
    let query = match sql {
        Some(text) => Query::sql(source.id, text),
        None => Query::Browse(BrowseQuery {
            source: source.id,
            schema_revision: source.schema_revision,
            limit: None,
            ..BrowseQuery::default()
        }),
    };
    // Drain the cursor: a bounded preview could stop before the damaged rows.
    let drain = || -> Result<(), QueryError> {
        let mut cursor = backend.query(query, Cancellation::default())?;
        while cursor.next_batch()?.is_some() {}
        Ok(())
    };
    match drain() {
        Ok(()) => Err(format!("{} read without error", path.display()).into()),
        Err(error) => Ok(error),
    }
}

/// Damage found only while reading rows is classified like open-time problems: broken
/// Parquet pages, late CSV rows with extra fields or mistyped values, and the failing
/// dataset part. User SQL mistakes keep their raw engine error.
#[test]
fn scan_failures_report_classified_problems() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let good = temp.path().join("good.parquet");
    Connection::open_in_memory()?.execute(
        "COPY (SELECT range AS id, 'value ' || range AS s FROM range(200000)) TO ? (FORMAT parquet)",
        [good.to_string_lossy().as_ref()],
    )?;
    // Overwrite data pages but keep the footer, so the file still opens.
    let mut bytes = fs::read(&good)?;
    let len = bytes.len();
    bytes[len / 10..len / 2].fill(0);
    let damaged = temp.path().join("damaged.parquet");
    fs::write(&damaged, &bytes)?;
    for sql in [None, Some("SELECT sum(length(s)) FROM current_file")] {
        let error = scan_error(&backend, &damaged, sql)?;
        assert!(
            matches!(
                error,
                QueryError::Unreadable {
                    problem: FileProblem::CorruptData,
                    ..
                }
            ),
            "{sql:?}: {error:?}"
        );
    }
    let error = scan_error(&backend, &good, Some("SELECT missing FROM current_file"))?;
    assert!(matches!(error, QueryError::Engine(_)), "{error:?}");

    let dataset = temp.path().join("dataset");
    fs::create_dir(&dataset)?;
    fs::copy(&good, dataset.join("part-0.parquet"))?;
    fs::copy(&damaged, dataset.join("part-1.parquet"))?;
    let error = scan_error(&backend, &dataset, None)?;
    assert!(
        matches!(
            &error,
            QueryError::Dataset(rowglide_core::DatasetError::Part { part, source })
                if part == std::path::Path::new("part-1.parquet")
                    && matches!(**source, QueryError::Unreadable { problem: FileProblem::CorruptData, .. })
        ),
        "{error:?}"
    );

    // Rows beyond the 20,480-row inference sample; the header is line 1. A small file
    // with an extra field fails the full sniff and falls back to the sample, so it
    // still opens and only the scan reports the row.
    let rows = (0..30_000)
        .map(|i| format!("{i},x{i}\n"))
        .collect::<String>();
    let columns = temp.path().join("columns.csv");
    fs::write(&columns, format!("id,name\n{rows}1,2,3\n"))?;
    let error = scan_error(&backend, &columns, None)?;
    assert!(
        matches!(
            &error,
            QueryError::Unreadable {
                problem: FileProblem::CsvColumns { line: 30_002 },
                ..
            }
        ),
        "{error:?}"
    );
    // Only files above the full-sniff limit infer from a sample and can meet a value
    // that does not fit later.
    let (value, line) = large_csv(temp.path(), "value.csv", "oops,y\n")?;
    let error = scan_error(&backend, &value, None)?;
    assert!(
        matches!(
            &error,
            QueryError::Unreadable { problem: FileProblem::CsvValue { line: reported }, .. }
                if *reported == line
        ),
        "{error:?}"
    );
    Ok(())
}

/// Run `sql` against `source` and return the first row as strings.
fn sql_row(
    backend: &DuckDbBackend,
    source: &rowglide_core::Source,
    sql: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    let cancel = Cancellation::default();
    let result = Preview::collect(
        backend.query(Query::sql(source.id, sql), cancel.clone())?,
        &cancel,
    )?;
    let batch = result.batches.first().ok_or("SQL returned no batch")?;
    Ok(batch
        .columns()
        .iter()
        .map(|column| arrow_cast::display::array_value_to_string(column, 0))
        .collect::<Result<Vec<_>, _>>()?)
}

/// Rows with fewer fields than the header read as NULL in the missing columns instead
/// of collapsing the file into one column of whole lines, even next to a quoted field
/// spanning lines (which DuckDB's parallel reader cannot pad). A single-column file
/// whose values contain commas stays one column, and TSV pads like CSV.
#[test]
fn short_rows_are_padded_with_null() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let short = temp.path().join("short.csv");
    fs::write(
        &short,
        "id,name,score\n1,\"Zhang\nSan\",2.5\n2,Li\n3\n4,Wang,4.5\n",
    )?;
    let source = backend.open(&short, Cancellation::default())?;
    assert!(source.null_padding);
    let names = source
        .schema
        .fields()
        .iter()
        .map(|field| field.name().as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["id", "name", "score"]);
    assert_eq!(column_type(&source, "id")?, arrow_schema::DataType::Int64);
    assert_eq!(
        column_type(&source, "score")?,
        arrow_schema::DataType::Float64
    );
    assert_eq!(
        browse_lines(&backend, &source, "")?,
        ["1|Zhang\nSan|2.5", "2|Li|", "3||", "4|Wang|4.5"]
    );
    assert_eq!(
        sql_row(
            &backend,
            &source,
            "SELECT count(*), count(name), count(score) FROM current_file"
        )?,
        ["4", "3", "2"]
    );
    let reloaded = backend.reload(source.id, Cancellation::default())?;
    assert!(reloaded.null_padding);

    let single = temp.path().join("single.csv");
    fs::write(&single, "text\nhello\nhi, there\nok\nfine\n")?;
    let single = backend.open(&single, Cancellation::default())?;
    assert!(!single.null_padding);
    assert_eq!(single.schema.fields().len(), 1);
    assert_eq!(browse_lines(&backend, &single, "there")?, ["hi, there"]);

    let complete = temp.path().join("complete.csv");
    fs::write(&complete, "a,b\n1,x\n2,y\n")?;
    assert!(
        !backend
            .open(&complete, Cancellation::default())?
            .null_padding
    );

    let tsv = temp.path().join("short.tsv");
    fs::write(&tsv, "a\tb\tc\n1\tx\t2\n2\n3\ty\n")?;
    let tsv = backend.open(&tsv, Cancellation::default())?;
    assert!(tsv.null_padding);
    assert_eq!(browse_lines(&backend, &tsv, "")?, ["1|x|2", "2||", "3|y|"]);
    Ok(())
}

/// A short row after the inference sample fails scans as `CsvMissingColumns`;
/// `pad_rows` rereads the file with NULL there, keeping its ID, and reloads keep the
/// padding. Parquet cannot be padded.
#[test]
fn late_short_rows_are_padded_on_request() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let (path, line) = large_csv(temp.path(), "late.csv", "42\n")?;
    let source = backend.open(&path, Cancellation::default())?;
    assert!(!source.null_padding);
    let error = scan_error(&backend, &path, None)?;
    assert!(
        matches!(
            &error,
            QueryError::Unreadable { problem: FileProblem::CsvMissingColumns { line: reported }, .. }
                if *reported == line
        ),
        "{error:?}"
    );
    let padded = backend.pad_rows(source.id, Cancellation::default())?;
    assert_eq!(padded.id, source.id);
    assert_eq!(padded.schema_revision, source.schema_revision + 1);
    assert!(padded.null_padding);
    assert_eq!(
        sql_row(
            &backend,
            &padded,
            "SELECT count(*), count(name), max(id) FROM current_file"
        )?,
        ["1200001", "1200000", "1199999"]
    );
    assert!(
        backend
            .reload(source.id, Cancellation::default())?
            .null_padding
    );

    let parquet = temp.path().join("plain.parquet");
    Connection::open_in_memory()?.execute(
        "COPY (SELECT 1 AS id) TO ? (FORMAT parquet)",
        [parquet.to_string_lossy().as_ref()],
    )?;
    let parquet = backend.open(&parquet, Cancellation::default())?;
    assert!(matches!(
        backend.pad_rows(parquet.id, Cancellation::default()),
        Err(QueryError::Request(
            rowglide_core::RequestError::Unsupported(rowglide_core::Operation::PadRows)
        ))
    ));
    Ok(())
}

/// Fields past the header are kept in extra text columns named like DuckDB's own
/// (`column3`, `column4`). In the sniffed rows such rows would otherwise collapse the
/// file into one column; here they sit next to a quoted field spanning lines and a
/// short row, which is padded. Reloads and text fallbacks keep the extra columns.
#[test]
fn long_rows_keep_their_extra_fields() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let long = temp.path().join("long.csv");
    fs::write(
        &long,
        "id,name,score\n1,x,2.5\n2,\"y\nq\",3.5,extra,more\n3,z,4.5\n4,w\n",
    )?;
    let source = backend.open(&long, Cancellation::default())?;
    assert_eq!(source.extra_columns, 2);
    assert!(!source.widest_row_scanned);
    assert!(source.null_padding);
    let names = source
        .schema
        .fields()
        .iter()
        .map(|field| field.name().as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["id", "name", "score", "column3", "column4"]);
    assert_eq!(
        column_type(&source, "score")?,
        arrow_schema::DataType::Float64
    );
    assert_eq!(
        column_type(&source, "column3")?,
        arrow_schema::DataType::Utf8
    );
    assert_eq!(
        browse_lines(&backend, &source, "")?,
        ["1|x|2.5||", "2|y\nq|3.5|extra|more", "3|z|4.5||", "4|w|||"]
    );
    assert_eq!(
        sql_row(
            &backend,
            &source,
            "SELECT count(*), sum(score), string_agg(column4, '') FROM current_file"
        )?,
        ["4", "10.5", "more"]
    );
    let reloaded = backend.reload(source.id, Cancellation::default())?;
    assert_eq!(reloaded.extra_columns, 2);
    assert_eq!(reloaded.schema.fields().len(), 5);
    let text = backend.text_fallback(source.id, Cancellation::default())?;
    assert_eq!(text.extra_columns, 2);
    Ok(())
}

/// A row with more than 16,384 fields is too wide to keep as columns: widening fails
/// with `LimitError::CsvFields` instead of building a huge layout.
#[test]
fn rows_too_wide_to_widen_fail_explicitly() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let rows = (0..30_000).map(|i| format!("{i},x\n")).collect::<String>();
    let path = temp.path().join("wide.csv");
    fs::write(&path, format!("id,name\n{rows}{}v\n", "v,".repeat(16_384)))?;
    let source = backend.open(&path, Cancellation::default())?;
    let result = backend.widen_rows(source.id, Cancellation::default());
    assert!(
        matches!(
            result,
            Err(QueryError::Limit(rowglide_core::LimitError::CsvFields {
                fields: 16_384
            }))
        ),
        "{result:?}"
    );
    Ok(())
}

/// A delimiter ending every line gives the header an empty last field, which DuckDB
/// names like a generated column. That column belongs to the header: it is not an extra
/// column, with or without short rows; only fields past it are.
#[test]
fn trailing_delimiters_are_not_extra_fields() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    for (name, text, padded, extra, lines) in [
        (
            "trailing.csv",
            "a,b,\n1,2,\n3,4,\n",
            false,
            0,
            &["1|2|", "3|4|"][..],
        ),
        (
            "short.csv",
            "a,b,\n1,2,\n3\n",
            true,
            0,
            &["1|2|", "3||"][..],
        ),
        (
            "long.csv",
            "a,b,\n1,2,x\n3,4,y,z\n5,6,w\n7,8,\n",
            true,
            1,
            &["1|2|x|", "3|4|y|z", "5|6|w|", "7|8||"][..],
        ),
        ("tabs.tsv", "a\tb\t\n1\t2\t\n", false, 0, &["1|2|"][..]),
    ] {
        let path = temp.path().join(name);
        fs::write(&path, text)?;
        let source = backend.open(&path, Cancellation::default())?;
        assert_eq!(source.null_padding, padded, "{name}");
        assert_eq!(source.extra_columns, extra, "{name}");
        assert_eq!(source.schema.fields().len(), 3 + extra, "{name}");
        assert_eq!(browse_lines(&backend, &source, "")?, lines, "{name}");
    }
    Ok(())
}

/// A long row after the inference sample fails scans as `CsvColumns`; `widen_rows`
/// finds the widest row of the whole file, past the first wide one and also in a file
/// whose sniffed rows already had an extra field, and rereads it with every field
/// kept, keeping its ID. Reloads keep the columns. Parquet cannot be widened.
#[test]
fn late_long_rows_are_widened_on_request() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let rows = (0..30_000)
        .map(|i| format!("{i},x{i}\n"))
        .collect::<String>();
    let path = temp.path().join("late.csv");
    fs::write(
        &path,
        format!("id,name\n{rows}30000,y,extra\n30001,z\n30002,w,a,b,c\n"),
    )?;
    let source = backend.open(&path, Cancellation::default())?;
    assert_eq!(source.extra_columns, 0);
    assert!(!source.null_padding);
    let error = scan_error(&backend, &path, None)?;
    assert!(
        matches!(
            &error,
            QueryError::Unreadable {
                problem: FileProblem::CsvColumns { line: 30_002 },
                ..
            }
        ),
        "{error:?}"
    );
    let widened = backend.widen_rows(source.id, Cancellation::default())?;
    assert_eq!(widened.id, source.id);
    assert_eq!(widened.schema_revision, source.schema_revision + 1);
    assert_eq!(widened.extra_columns, 3);
    assert!(widened.widest_row_scanned);
    assert_eq!(widened.schema.fields().len(), 5);
    assert_eq!(
        sql_row(
            &backend,
            &widened,
            "SELECT count(*), max(id), string_agg(concat_ws('/', name, column2, column3, column4), ' ' ORDER BY id) FILTER (WHERE id >= 29999) FROM current_file"
        )?,
        ["30003", "30002", "x29999 y/extra z w/a/b/c"]
    );
    let reloaded = backend.reload(source.id, Cancellation::default())?;
    assert_eq!(reloaded.extra_columns, 3);
    assert!(!reloaded.widest_row_scanned);

    // Sniffed rows with one extra field, and a later row with three.
    let early = temp.path().join("early.csv");
    fs::write(&early, format!("id,name\n0,a,b\n{rows}30000,y,1,2,3\n"))?;
    let source = backend.open(&early, Cancellation::default())?;
    assert_eq!(source.extra_columns, 1);
    assert!(matches!(
        scan_error(&backend, &early, None)?,
        QueryError::Unreadable {
            problem: FileProblem::CsvColumns { .. },
            ..
        }
    ));
    let widened = backend.widen_rows(source.id, Cancellation::default())?;
    assert_eq!(widened.extra_columns, 3);
    assert_eq!(
        sql_row(
            &backend,
            &widened,
            "SELECT count(*), string_agg(concat_ws('/', column2, column3, column4), ' ' ORDER BY id) FROM current_file WHERE column2 IS NOT NULL"
        )?,
        ["2", "b 1/2/3"]
    );

    let parquet = temp.path().join("plain.parquet");
    Connection::open_in_memory()?.execute(
        "COPY (SELECT 1 AS id) TO ? (FORMAT parquet)",
        [parquet.to_string_lossy().as_ref()],
    )?;
    let parquet = backend.open(&parquet, Cancellation::default())?;
    assert!(matches!(
        backend.widen_rows(parquet.id, Cancellation::default()),
        Err(QueryError::Request(
            rowglide_core::RequestError::Unsupported(rowglide_core::Operation::WidenRows)
        ))
    ));
    Ok(())
}

/// Write `id,name` rows past the 16 MiB full-sniff limit, then `tail`, to `dir/name`.
/// Returns the path and the 1-based line number of `tail`'s first line.
fn large_csv(
    dir: &std::path::Path,
    name: &str,
    tail: &str,
) -> Result<(std::path::PathBuf, u64), Box<dyn Error>> {
    const ROWS: u64 = 1_200_000;
    let mut text = String::with_capacity(20 * 1024 * 1024);
    text.push_str("id,name\n");
    for i in 0..ROWS {
        text.push_str(&format!("{i},x{i}\n"));
    }
    assert!(
        text.len() > 16 * 1024 * 1024,
        "fixture must exceed the sniff limit"
    );
    text.push_str(tail);
    let path = dir.join(name);
    fs::write(&path, text)?;
    Ok((path, ROWS + 2))
}

/// Return the Arrow type of `column` in `source`'s registered schema.
fn column_type(
    source: &rowglide_core::Source,
    column: &str,
) -> Result<arrow_schema::DataType, Box<dyn Error>> {
    Ok(source.schema.field_with_name(column)?.data_type().clone())
}

/// Small files infer types from every row, so a late misfit makes the column text at
/// once. Large files infer from a sample; after a scan meets a misfit, the text
/// fallback finds every failing column (including one whose bad values share rows with
/// another's, which needs a second pass), rereads them as text, keeps other types and
/// the source ID, and survives reloads. A second fallback finds nothing to change.
#[test]
fn csv_types_fit_every_row_or_fall_back_to_text() -> Result<(), Box<dyn Error>> {
    use arrow_schema::DataType;
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let rows = (0..30_000)
        .map(|i| format!("{i},x{i}\n"))
        .collect::<String>();
    let small = temp.path().join("small.csv");
    fs::write(&small, format!("id,name\n{rows}oops,y\n"))?;
    let source = backend.open(&small, Cancellation::default())?;
    assert_eq!(column_type(&source, "id")?, DataType::Utf8);
    assert!(source.text_columns.is_empty());
    scan_error(&backend, &small, None)
        .err()
        .ok_or("small file failed")?;

    // More misfit `id` rows than one pass records, then `code`'s only misfit: the
    // first pass stops recording before reaching it, so a second pass must find it.
    let mut text = String::with_capacity(24 * 1024 * 1024);
    text.push_str("id,name,code\n");
    for i in 0..1_200_000_u64 {
        text.push_str(&format!("{i},x{i},{i}\n"));
    }
    for _ in 0..10_001 {
        text.push_str("oops,y,1\n");
    }
    text.push_str("oops,y,bad\n");
    let large = temp.path().join("large.csv");
    fs::write(&large, text)?;
    let source = backend.open(&large, Cancellation::default())?;
    assert_eq!(column_type(&source, "id")?, DataType::Int64);
    assert_eq!(column_type(&source, "code")?, DataType::Int64);
    let error = scan_error(&backend, &large, None)?;
    assert!(
        matches!(
            error,
            QueryError::Unreadable {
                problem: FileProblem::CsvValue { .. },
                ..
            }
        ),
        "{error:?}"
    );
    let retyped = backend.text_fallback(source.id, Cancellation::default())?;
    assert_eq!(retyped.id, source.id);
    assert_eq!(retyped.schema_revision, source.schema_revision + 1);
    assert_eq!(retyped.text_columns, ["id", "code"]);
    assert_eq!(column_type(&retyped, "id")?, DataType::Utf8);
    assert_eq!(column_type(&retyped, "code")?, DataType::Utf8);
    if let Ok(error) = scan_error(&backend, &large, None) {
        return Err(format!("fallback still fails: {error:?}").into());
    }
    let again = backend.text_fallback(source.id, Cancellation::default())?;
    assert_eq!(again.schema_revision, retyped.schema_revision);
    assert_eq!(again.text_columns, retyped.text_columns);
    let reloaded = backend.reload(source.id, Cancellation::default())?;
    assert_eq!(reloaded.text_columns, retyped.text_columns);
    assert_eq!(column_type(&reloaded, "id")?, DataType::Utf8);

    let parquet = temp.path().join("plain.parquet");
    Connection::open_in_memory()?.execute(
        "COPY (SELECT 1 AS id) TO ? (FORMAT parquet)",
        [parquet.to_string_lossy().as_ref()],
    )?;
    let parquet = backend.open(&parquet, Cancellation::default())?;
    assert!(matches!(
        backend.text_fallback(parquet.id, Cancellation::default()),
        Err(QueryError::Request(
            rowglide_core::RequestError::Unsupported(rowglide_core::Operation::TextFallback)
        ))
    ));
    Ok(())
}

/// TSV forces a tab delimiter, so commas stay inside values; gzip and zstd CSV/TSV
/// files open by name and read like their plain forms.
#[test]
fn tsv_and_compressed_delimited_files_open() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let tsv = temp.path().join("plain.tsv");
    fs::write(&tsv, "id\tname\n1\tx, y\n2\tz; w\n")?;
    let conn = Connection::open_in_memory()?;
    let gz = temp.path().join("rows.csv.gz");
    let zst = temp.path().join("rows.TSV.zst");
    conn.execute(
        "COPY (SELECT range AS id, 'a, ' || range AS name FROM range(3)) TO ? (FORMAT csv, COMPRESSION gzip)",
        [gz.to_string_lossy().as_ref()],
    )?;
    conn.execute(
        "COPY (SELECT range AS id, 'a, ' || range AS name FROM range(3)) TO ? (FORMAT csv, DELIMITER '\t', COMPRESSION zstd)",
        [zst.to_string_lossy().as_ref()],
    )?;
    for (path, format, rows) in [
        (&tsv, SourceFormat::Tsv, 2),
        (&gz, SourceFormat::Csv, 3),
        (&zst, SourceFormat::Tsv, 3),
    ] {
        let source = backend.open(path, Cancellation::default())?;
        assert_eq!(source.format, format, "{}", path.display());
        assert_eq!(source.schema.fields().len(), 2, "{}", path.display());
        let cancel = Cancellation::default();
        let preview = Preview::collect(
            backend.query(
                Query::Browse(BrowseQuery {
                    source: source.id,
                    ..BrowseQuery::default()
                }),
                cancel.clone(),
            )?,
            &cancel,
        )?;
        assert_eq!(preview.rows, rows, "{}", path.display());
        let names = arrow_cast::display::array_value_to_string(preview.batches[0].column(1), 0)?;
        assert!(names.contains(", "), "{names}");
    }
    Ok(())
}

/// Collect every row of a Browse query (optionally searching `search`) as strings,
/// one `|`-joined line per row.
fn browse_lines(
    backend: &DuckDbBackend,
    source: &rowglide_core::Source,
    search: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    let cancel = Cancellation::default();
    let preview = Preview::collect(
        backend.query(
            Query::Browse(BrowseQuery {
                source: source.id,
                schema_revision: source.schema_revision,
                search: search.into(),
                ..BrowseQuery::default()
            }),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    let mut lines = Vec::new();
    for batch in &preview.batches {
        for row in 0..batch.num_rows() {
            let cells = batch
                .columns()
                .iter()
                .map(|column| arrow_cast::display::array_value_to_string(column, row))
                .collect::<Result<Vec<_>, _>>()?;
            lines.push(cells.join("|"));
        }
    }
    Ok(lines)
}

/// Resolve an encoding label that the test relies on.
fn encoding(label: &str) -> Result<TextEncoding, Box<dyn Error>> {
    Ok(TextEncoding::for_label(label).ok_or(format!("unknown encoding {label}"))?)
}

/// GBK files are detected and read through a UTF-8 copy, even pipe-delimited ones whose
/// characters contain the delimiter byte, and even gzip-compressed ones. UTF-8 with a
/// stray invalid byte stays UTF-8, with the byte replaced.
#[test]
fn non_utf8_delimited_files_are_converted() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    // A GBK character whose second byte is `|`, which a byte-level reader would split.
    let tricky = ('\u{4e00}'..='\u{9fa5}')
        .find(|c| {
            let text = c.to_string();
            let (bytes, _, _) = encoding_rs::GBK.encode(&text);
            bytes.get(1) == Some(&b'|')
        })
        .ok_or("no GBK character ends in |")?;
    let text = format!(
        "名字|城市|备注\n张三|北京|今天天气很好{tricky}\n李四|上海|我们一起去公园散步\n\
         王五|广州|这个价格比较合理\n"
    );
    let (gbk, _, unmappable) = encoding_rs::GBK.encode(&text);
    assert!(!unmappable);
    let path = temp.path().join("gbk.csv");
    fs::write(&path, &gbk)?;
    let source = backend.open(&path, Cancellation::default())?;
    let detected = source.encoding.ok_or("CSV has no encoding")?;
    assert_eq!(detected.encoding, encoding("gbk")?);
    assert!(!detected.lossy);
    let names = source
        .schema
        .fields()
        .iter()
        .map(|field| field.name().as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["名字", "城市", "备注"]);
    assert_eq!(
        browse_lines(&backend, &source, "")?,
        [
            format!("张三|北京|今天天气很好{tricky}"),
            "李四|上海|我们一起去公园散步".to_owned(),
            "王五|广州|这个价格比较合理".to_owned(),
        ]
    );
    assert_eq!(browse_lines(&backend, &source, "上海")?.len(), 1);
    let cancel = Cancellation::default();
    let result = Preview::collect(
        backend.query(
            Query::sql(
                source.id,
                "SELECT 城市 FROM current_file WHERE 名字 = '王五'",
            ),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    assert_eq!(
        arrow_cast::display::array_value_to_string(result.batches[0].column(0), 0)?,
        "广州"
    );

    let redetected = backend.redetect_encoding(source.id, Cancellation::default())?;
    assert_eq!(redetected.id, source.id);
    assert_eq!(redetected.schema_revision, source.schema_revision + 1);
    assert_eq!(redetected.encoding, source.encoding);
    assert_eq!(redetected.schema.fields().len(), 3);

    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut encoder, &gbk)?;
    let gz = temp.path().join("gbk.csv.gz");
    fs::write(&gz, encoder.finish()?)?;
    let compressed = backend.open(&gz, Cancellation::default())?;
    assert_eq!(compressed.encoding, source.encoding);
    assert_eq!(browse_lines(&backend, &compressed, "广州")?.len(), 1);

    // Changes are detected on the original file, not on its UTF-8 copy.
    assert!(!backend.source_changed(source.id)?);
    fs::write(&path, [gbk.as_ref(), b"\n"].concat())?;
    assert!(backend.source_changed(source.id)?);

    let utf8 = temp.path().join("utf8.csv");
    fs::write(&utf8, text.replace('|', ","))?;
    let plain = backend.open(&utf8, Cancellation::default())?;
    let plain_encoding = plain.encoding.ok_or("no encoding")?;
    assert_eq!(plain_encoding.encoding, TextEncoding::UTF_8);
    assert!(!plain_encoding.lossy);

    let stray = temp.path().join("stray.csv");
    fs::write(
        &stray,
        [text.replace('|', ",").as_bytes(), b"\xff,x,y\n"].concat(),
    )?;
    let stray = backend.open(&stray, Cancellation::default())?;
    let stray_encoding = stray.encoding.ok_or("no encoding")?;
    assert_eq!(stray_encoding.encoding, TextEncoding::UTF_8);
    assert!(stray_encoding.lossy);
    assert_eq!(browse_lines(&backend, &stray, "广州")?.len(), 1);

    let parquet = temp.path().join("plain.parquet");
    Connection::open_in_memory()?.execute(
        "COPY (SELECT 1 AS id) TO ? (FORMAT parquet)",
        [parquet.to_string_lossy().as_ref()],
    )?;
    let parquet = backend.open(&parquet, Cancellation::default())?;
    assert!(parquet.encoding.is_none());
    assert!(matches!(
        backend.redetect_encoding(parquet.id, Cancellation::default()),
        Err(QueryError::Request(
            rowglide_core::RequestError::Unsupported(rowglide_core::Operation::DetectEncoding)
        ))
    ));
    Ok(())
}

/// A large file whose sampled start is ASCII opens as UTF-8; GBK text after the sample
/// fails the scan as `NotUtf8`, and detecting again from every byte repairs it. Later
/// reinspections keep detecting from every byte instead of returning to UTF-8.
#[test]
fn late_non_utf8_text_is_found_by_whole_file_detection() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let mut text = String::with_capacity(20 * 1024 * 1024);
    text.push_str("id,name\n");
    for i in 0..1_200_000_u64 {
        text.push_str(&format!("{i},name{i}\n"));
    }
    let mut bytes = text.into_bytes();
    let (tail, _, _) = encoding_rs::GBK.encode("1200000,张三\n1200001,北京欢迎你\n");
    bytes.extend_from_slice(&tail);
    let path = temp.path().join("late.csv");
    fs::write(&path, bytes)?;
    let source = backend.open(&path, Cancellation::default())?;
    assert_eq!(
        source.encoding.map(|encoding| encoding.encoding),
        Some(TextEncoding::UTF_8)
    );
    let error = scan_error(&backend, &path, None)?;
    assert!(
        matches!(
            error,
            QueryError::Unreadable {
                problem: FileProblem::NotUtf8,
                ..
            }
        ),
        "{error:?}"
    );
    let repaired = backend.redetect_encoding(source.id, Cancellation::default())?;
    let gbk = Some(encoding("gbk")?);
    assert_eq!(repaired.encoding.map(|encoding| encoding.encoding), gbk);
    assert_eq!(
        browse_lines(&backend, &repaired, "北京")?,
        ["1200001|北京欢迎你"]
    );
    let reloaded = backend.reload(source.id, Cancellation::default())?;
    assert_eq!(reloaded.encoding.map(|encoding| encoding.encoding), gbk);
    Ok(())
}

/// Write `{"id": N, "name": "xN"}` lines past the 16 MiB whole-file inference limit,
/// then `tail`, to `dir/name`. Returns the path and the 1-based line number of
/// `tail`'s first line.
fn large_jsonl(
    dir: &std::path::Path,
    name: &str,
    tail: &str,
) -> Result<(std::path::PathBuf, u64), Box<dyn Error>> {
    const ROWS: u64 = 600_000;
    let mut text = String::with_capacity(24 * 1024 * 1024);
    for i in 0..ROWS {
        text.push_str(&format!("{{\"id\": {i}, \"name\": \"x{i}\"}}\n"));
    }
    assert!(
        text.len() > 16 * 1024 * 1024,
        "fixture must exceed the inference limit"
    );
    text.push_str(tail);
    let path = dir.join(name);
    fs::write(&path, text)?;
    Ok((path, ROWS + 1))
}

/// JSON Lines files open with inferred nested types and no footer row count, and
/// support Browse search, sorting, SQL and compressed input like CSV.
#[test]
fn jsonl_nested_types_browse_and_sql() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let lines = concat!(
        "{\"id\": 2, \"city\": \"Tokyo\", \"tags\": [\"a\", \"b\"], \"geo\": {\"lat\": 35.6}}\n",
        "{\"id\": 1, \"city\": \"London\", \"tags\": [], \"geo\": {\"lat\": 51.5}}\n",
        "{\"id\": 3, \"city\": \"London\", \"tags\": null, \"geo\": null}\n",
    );
    let path = temp.path().join("people's data.jsonl");
    fs::write(&path, lines)?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    assert_eq!(source.format, SourceFormat::JsonLines);
    assert_eq!(source.rows, None);
    assert!(source.parquet.is_none() && source.whole_types);
    assert!(matches!(
        column_type(&source, "id")?,
        arrow_schema::DataType::Int64
    ));
    assert!(matches!(
        column_type(&source, "tags")?,
        arrow_schema::DataType::List(_)
    ));
    assert!(matches!(
        column_type(&source, "geo")?,
        arrow_schema::DataType::Struct(_)
    ));
    let cancel = Cancellation::default();
    let preview = Preview::collect(
        backend.query(
            Query::Browse(BrowseQuery {
                source: source.id,
                search: "London".into(),
                sort: Some(Sort {
                    column: 0,
                    descending: true,
                }),
                ..BrowseQuery::default()
            }),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    assert_eq!(preview.rows, 2);
    let id = preview.batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .ok_or("Expected integer ID")?;
    assert_eq!((id.value(0), id.value(1)), (3, 1));
    assert_eq!(
        sql_row(
            &backend,
            &source,
            "SELECT count(*), max(geo.lat), sum(len(tags)) FROM current_file"
        )?,
        ["3", "51.5", "2"]
    );

    let compressed = temp.path().join("people.ndjson.gz");
    let mut encoder =
        flate2::write::GzEncoder::new(fs::File::create(&compressed)?, flate2::Compression::fast());
    std::io::Write::write_all(&mut encoder, lines.as_bytes())?;
    encoder.finish()?;
    let source = backend.open(&compressed, Cancellation::default())?;
    assert_eq!(source.format, SourceFormat::JsonLines);
    assert_eq!(
        sql_row(&backend, &source, "SELECT count(*) FROM current_file")?,
        ["3"]
    );
    Ok(())
}

/// Broken JSON Lines report their line when opening or scanning; empty files are
/// rejected; text in another encoding is converted like CSV.
#[test]
fn jsonl_problems_name_lines_and_encodings_convert() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let broken = temp.path().join("broken.jsonl");
    fs::write(&broken, "{\"a\": 1}\n{\"a\": 2\n{\"a\": 3}\n")?;
    assert_eq!(
        problem(&backend, &broken),
        Some(FileProblem::JsonSyntax { line: 3 })
    );
    let empty = temp.path().join("empty.jsonl");
    fs::write(&empty, " \n\n")?;
    assert_eq!(problem(&backend, &empty), Some(FileProblem::EmptyText));

    // The reader continues the unfinished value past its newline and fails on the
    // next (here empty) line.
    let (late, line) = large_jsonl(temp.path(), "late.jsonl", "{\"id\": 1, \"name\"\n")?;
    let error = scan_error(&backend, &late, None)?;
    assert!(
        matches!(
            &error,
            QueryError::Unreadable { problem: FileProblem::JsonSyntax { line: reported }, .. }
                if *reported == line + 1
        ),
        "{error:?}"
    );

    let gbk = temp.path().join("gbk.jsonl");
    let (bytes, _, _) = encoding_rs::GBK.encode("{\"城市\": \"北京\"}\n{\"城市\": \"上海\"}\n");
    fs::write(&gbk, &bytes)?;
    let source = backend.open(&gbk, Cancellation::default())?;
    assert!(
        source
            .encoding
            .is_some_and(|encoding| !encoding.encoding.is_utf8())
    );
    assert_eq!(
        sql_row(
            &backend,
            &source,
            "SELECT string_agg(城市, ',') FROM current_file"
        )?,
        ["北京,上海"]
    );
    Ok(())
}

/// A value past the inference sample that does not fit its column reports its line;
/// `text_fallback` then infers the types from every line, widening that column, and a
/// second call changes nothing. Padding and extra columns stay CSV-only.
#[test]
fn jsonl_late_values_widen_on_request() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let (path, line) = large_jsonl(
        temp.path(),
        "value.jsonl",
        "{\"id\": \"oops\", \"name\": \"y\"}\n",
    )?;
    let error = scan_error(&backend, &path, None)?;
    assert!(
        matches!(
            &error,
            QueryError::Unreadable { problem: FileProblem::JsonValue { line: reported }, .. }
                if *reported == line
        ),
        "{error:?}"
    );
    let source = backend.open(&path, Cancellation::default())?;
    assert!(!source.whole_types);
    assert!(matches!(
        column_type(&source, "id")?,
        arrow_schema::DataType::Int64
    ));
    let widened = backend.text_fallback(source.id, Cancellation::default())?;
    assert_eq!(widened.id, source.id);
    assert!(widened.whole_types);
    assert_eq!(widened.schema_revision, source.schema_revision + 1);
    assert!(!matches!(
        column_type(&widened, "id")?,
        arrow_schema::DataType::Int64
    ));
    assert_eq!(
        sql_row(&backend, &widened, "SELECT count(*) FROM current_file")?,
        [line.to_string()]
    );
    let again = backend.text_fallback(source.id, Cancellation::default())?;
    assert_eq!(again.schema_revision, widened.schema_revision);
    assert!(matches!(
        backend.pad_rows(source.id, Cancellation::default()),
        Err(QueryError::Request(
            rowglide_core::RequestError::Unsupported(rowglide_core::Operation::PadRows)
        ))
    ));
    Ok(())
}
