//! Folder-based Parquet datasets read through the real DuckDB backend.

use arrow_schema::DataType;
use duckdb::Connection;
use rowglide_core::{
    Backend, BrowseQuery, Cancellation, DatasetError, DatasetSummary, DuckDbBackend, FileProblem,
    Preview, Query, QueryError,
};
use std::{error::Error, fs, path::Path};

/// Run DuckDB statements that write fixture files; `{dir}` is replaced by `dir`.
fn write(dir: &Path, statements: &str) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(dir)?;
    Connection::open_in_memory()?
        .execute_batch(&statements.replace("{dir}", &dir.display().to_string()))?;
    Ok(())
}

/// Collect a Browse page of `source` and return its row count.
fn browse_rows(backend: &DuckDbBackend, query: BrowseQuery) -> Result<usize, QueryError> {
    let cancel = Cancellation::default();
    Ok(Preview::collect(
        backend.query(Query::Browse(query), cancel.clone())?,
        &cancel,
    )?
    .rows)
}

/// A Hive-partitioned folder opens as one source with exact footer totals, typed
/// partition columns, partition filtering and dataset details.
#[test]
fn partitioned_folder_opens_as_one_source() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    // Brackets and stars in the folder name must not act as glob patterns.
    let root = temp.path().join("sales [2024]*");
    write(
        &root,
        "COPY (SELECT range AS id, range % 3 + 2022 AS year, 'r' || range AS note FROM range(30))
         TO '{dir}' (FORMAT parquet, PARTITION_BY (year));",
    )?;
    fs::write(root.join("_SUCCESS"), "")?;
    fs::write(root.join("notes.csv"), "a,b\n1,2\n")?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&root, Cancellation::default())?;
    assert_eq!(source.name, "sales [2024]*");
    assert_eq!(source.rows, Some(30));
    assert_eq!(
        source.dataset,
        Some(DatasetSummary {
            parts: 3,
            partitions: vec!["year".into()],
        })
    );
    let summary = source.parquet.as_ref().ok_or("missing Parquet summary")?;
    assert_eq!(summary.columns, 3);
    let names = source
        .schema
        .fields()
        .iter()
        .map(|field| field.name().as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["id", "note", "year"]);
    assert_eq!(source.schema.field(2).data_type(), &DataType::Int64);
    assert_eq!(backend.open(&root, Cancellation::default())?.id, source.id);

    assert_eq!(
        browse_rows(
            &backend,
            BrowseQuery {
                source: source.id,
                limit: Some(100),
                ..BrowseQuery::default()
            }
        )?,
        30
    );
    let cancel = Cancellation::default();
    let filtered = Preview::collect(
        backend.query(
            Query::sql(source.id, "SELECT * FROM current_file WHERE year = 2023"),
            cancel.clone(),
        )?,
        &cancel,
    )?;
    assert_eq!(filtered.rows, 10);

    let details = backend.schema_details(source.id, Cancellation::default())?;
    let detail_names = details
        .iter()
        .map(|row| row.field.name().as_str())
        .collect::<Vec<_>>();
    assert_eq!(detail_names, ["id", "note", "year"]);
    assert!(details[2].original_type.is_none());
    assert!(details[2].partition && !details[0].partition);
    assert!(rowglide_core::dataset_bytes(&root).is_some_and(|bytes| bytes > 0));
    assert_eq!(
        rowglide_core::dataset_bytes(&temp.path().join("missing")),
        None
    );
    assert_eq!(
        backend.columns(&root, &Cancellation::default())?,
        ["id", "note", "year"]
    );
    Ok(())
}

/// Schema details list partition columns in the registered column order, which need not
/// match the folder nesting order kept by the dataset summary.
#[test]
fn partition_details_follow_column_order() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("nested");
    write(
        &root,
        "COPY (SELECT range AS id, range % 2 + 2023 AS year, CASE WHEN range < 4 THEN 'north' ELSE 'south' END AS region FROM range(8))
         TO '{dir}' (FORMAT parquet, PARTITION_BY (year, region));",
    )?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&root, Cancellation::default())?;
    let columns = source
        .schema
        .fields()
        .iter()
        .map(|field| field.name().as_str())
        .collect::<Vec<_>>();
    let details = backend.schema_details(source.id, Cancellation::default())?;
    let detail_names = details
        .iter()
        .map(|row| row.field.name().as_str())
        .collect::<Vec<_>>();
    assert_eq!(detail_names, columns);
    assert_eq!(
        source.dataset.map(|dataset| dataset.partitions),
        Some(vec!["year".into(), "region".into()])
    );
    Ok(())
}

/// Parts must agree on top-level columns, order and logical types; nullability may differ.
#[test]
fn parts_with_different_schemas_are_rejected() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let backend = DuckDbBackend::default();
    let cases = [
        ("extra", "SELECT 1::BIGINT AS id, 'b' AS s, 2 AS extra"),
        ("type", "SELECT 1::INTEGER AS id, 'b' AS s"),
        ("order", "SELECT 'b' AS s, 1::BIGINT AS id"),
        ("nested", "SELECT 1::BIGINT AS id, {'x': 'b'} AS s"),
    ];
    for (name, second) in cases {
        let root = temp.path().join(name);
        write(
            &root,
            &format!(
                "COPY (SELECT 0::BIGINT AS id, 'a' AS s) TO '{{dir}}/part-0.parquet' (FORMAT parquet);
                 COPY ({second}) TO '{{dir}}/part-1.parquet' (FORMAT parquet);"
            ),
        )?;
        let error = backend.open(&root, Cancellation::default()).err();
        assert!(
            matches!(
                &error,
                Some(QueryError::Dataset(DatasetError::SchemaMismatch { part, reference }))
                    if part == Path::new("part-1.parquet") && reference == Path::new("part-0.parquet")
            ),
            "{name}: {error:?}"
        );
    }

    let root = temp.path().join("nullability");
    write(
        &root,
        "CREATE TABLE required (id BIGINT NOT NULL, s VARCHAR NOT NULL);
         INSERT INTO required VALUES (0, 'a');
         COPY required TO '{dir}/part-0.parquet' (FORMAT parquet);
         COPY (SELECT NULL::BIGINT AS id, NULL::VARCHAR AS s) TO '{dir}/part-1.parquet' (FORMAT parquet);",
    )?;
    assert_eq!(backend.open(&root, Cancellation::default())?.rows, Some(2));
    Ok(())
}

/// A broken part is named relative to the folder and keeps the classified cause.
#[test]
fn broken_part_is_named() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("broken");
    write(
        &root,
        "COPY (SELECT 1 AS id) TO '{dir}/part-0.parquet' (FORMAT parquet);",
    )?;
    fs::write(root.join("part-1.parquet"), "not parquet")?;
    let error = DuckDbBackend::default()
        .open(&root, Cancellation::default())
        .err();
    assert!(
        matches!(
            &error,
            Some(QueryError::Dataset(DatasetError::Part { part, source }))
                if part == Path::new("part-1.parquet")
                    && matches!(**source, QueryError::Unreadable { problem: FileProblem::NotParquet, .. })
        ),
        "{error:?}"
    );
    Ok(())
}

/// Adding a part marks the source changed; reloading reads the new snapshot.
#[test]
fn added_part_requires_reload() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("growing");
    write(
        &root,
        "COPY (SELECT range AS id FROM range(5)) TO '{dir}/part-0.parquet' (FORMAT parquet);",
    )?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&root, Cancellation::default())?;
    assert_eq!(source.rows, Some(5));
    assert!(!backend.source_changed(source.id)?);
    write(
        &root,
        "COPY (SELECT range AS id FROM range(7)) TO '{dir}/part-1.parquet' (FORMAT parquet);",
    )?;
    assert!(backend.source_changed(source.id)?);
    assert!(matches!(
        browse_rows(
            &backend,
            BrowseQuery {
                source: source.id,
                limit: Some(100),
                ..BrowseQuery::default()
            }
        ),
        Err(QueryError::SourceChanged)
    ));
    let reloaded = backend.reload(source.id, Cancellation::default())?;
    assert_eq!(reloaded.id, source.id);
    assert_eq!(reloaded.rows, Some(12));
    assert_eq!(reloaded.dataset.map(|dataset| dataset.parts), Some(2));
    assert!(!backend.source_changed(source.id)?);
    Ok(())
}
