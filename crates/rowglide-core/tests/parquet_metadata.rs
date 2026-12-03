//! Real Parquet footer inspection, typed metadata paging and error boundaries.

use arrow_schema::DataType;
use duckdb::Connection;
use rowglide_core::{Backend, Cancellation, DuckDbBackend, QueryError};
use std::{error::Error, fs};

/// Inspect nested schema and exact footer totals independently of query results.
#[test]
fn logical_schema_and_footer_summary() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("nested ' data.parquet");
    let conn = Connection::open_in_memory()?;
    conn.execute("COPY (SELECT i AS id, [i, NULL] AS items, [{'list': i, 'element': i}] AS root FROM range(5000) t(i)) TO ? (FORMAT PARQUET, COMPRESSION ZSTD, ROW_GROUP_SIZE 2048)", [path.to_string_lossy().as_ref()])?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    assert_eq!(source.rows, Some(5000));
    let summary = source.parquet.ok_or("Missing summary")?;
    assert_eq!(summary.columns, 3);
    assert_eq!(summary.file_bytes, fs::metadata(&path)?.len());
    assert!(summary.created_by.is_some());
    let schema = backend.schema_details(source.id, Cancellation::default())?;
    let names = schema
        .iter()
        .map(|row| row.field.name().as_str())
        .collect::<Vec<_>>();
    // List encoding wrappers are absent; genuine struct children remain visible.
    assert_eq!(names, ["id", "items", "root", "list", "element"]);
    let original: Vec<_> = schema.iter().map(|r| r.original_type.as_deref()).collect();
    assert_eq!(
        original,
        [
            "INT64 (INT_64)",
            "GROUP (LIST)",
            "GROUP (LIST)",
            "INT64 (INT_64)",
            "INT64 (INT_64)"
        ]
        .map(Some)
    );
    let depths: Vec<_> = schema.iter().map(|r| r.depth).collect();
    assert_eq!(depths, [0, 0, 0, 1, 1]);
    let DataType::List(element) = schema[1].field.data_type() else {
        return Err("Expected a logical list".into());
    };
    assert_eq!(element.data_type(), &DataType::Int64);
    assert!(element.is_nullable());
    Ok(())
}

/// Load wide file schemas without dropping or duplicating nodes; empty files retain columns.
#[test]
fn complete_wide_schema_for_empty_file() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("wide.parquet");
    let columns = (0..205)
        .map(|i| format!("{i}::BIGINT AS c{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let conn = Connection::open_in_memory()?;
    conn.execute(
        &format!("COPY (SELECT {columns} WHERE false) TO ? (FORMAT PARQUET)"),
        [path.to_string_lossy().as_ref()],
    )?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    assert_eq!(source.rows, Some(0));
    assert_eq!(source.parquet.ok_or("Missing summary")?.columns, 205);
    let fields = backend.schema_details(source.id, Cancellation::default())?;
    let names: Vec<_> = fields.iter().map(|row| row.field.name().clone()).collect();
    assert_eq!(names, (0..205).map(|i| format!("c{i}")).collect::<Vec<_>>());
    Ok(())
}

/// Surface cancellation and unsupported-source errors for supported footer details.
#[test]
fn detail_cancellation_and_errors() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("metadata.parquet");
    let conn = Connection::open_in_memory()?;
    conn.execute(
        "COPY (SELECT 1 AS id) TO ? (FORMAT PARQUET)",
        [path.to_string_lossy().as_ref()],
    )?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let cancel = Cancellation::default();
    cancel.cancel();
    assert!(matches!(
        backend.schema_details(source.id, cancel),
        Err(QueryError::Cancelled)
    ));
    assert!(
        backend
            .schema_details(999, Cancellation::default())
            .is_err()
    );
    let csv = temp.path().join("plain.csv");
    fs::write(&csv, "id\n1\n")?;
    let csv = backend.open(&csv, Cancellation::default())?;
    assert!(
        backend
            .schema_details(csv.id, Cancellation::default())
            .is_err()
    );
    fs::remove_file(path)?;
    assert!(
        backend
            .schema_details(source.id, Cancellation::default())
            .is_err()
    );
    Ok(())
}

/// Schema details read the footer directly, so a running data query never delays them,
/// and a cancelled details request leaves the data query untouched.
#[test]
fn schema_details_do_not_wait_for_data_queries() -> Result<(), Box<dyn Error>> {
    use std::{
        sync::{Arc, mpsc},
        thread,
        time::Duration,
    };
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("busy.parquet");
    let conn = Connection::open_in_memory()?;
    conn.execute(
        "COPY (SELECT 1 AS id) TO ? (FORMAT PARQUET)",
        [path.to_string_lossy().as_ref()],
    )?;
    let backend = Arc::new(DuckDbBackend::default());
    let source = backend.open(&path, Cancellation::default())?;
    let data_cancel = Cancellation::default();
    let cursor = backend.query(
        rowglide_core::Query::sql(source.id, "SELECT i FROM range(1000000) t(i)"),
        data_cancel.clone(),
    )?;
    let worker_backend = backend.clone();
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = sender.send(worker_backend.schema_details(source.id, Cancellation::default()));
    });
    assert!(receiver.recv_timeout(Duration::from_secs(5))?.is_ok());
    worker.join().map_err(|_| "Metadata worker panicked")?;

    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(matches!(
        backend.schema_details(source.id, cancelled),
        Err(QueryError::Cancelled)
    ));
    assert!(data_cancel.check().is_ok());
    drop(cursor);
    Ok(())
}

/// Two long SQL streams can run side by side, and Browse still runs beside both.
///
/// The unread cursors keep their streams (and engine slots) busy under backpressure.
#[test]
fn queries_run_beside_two_long_sql_streams() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("pair.parquet");
    let conn = Connection::open_in_memory()?;
    conn.execute(
        "COPY (SELECT 1 AS id) TO ? (FORMAT PARQUET)",
        [path.to_string_lossy().as_ref()],
    )?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let long = backend.query(
        rowglide_core::Query::sql(source.id, "SELECT i FROM range(100000000) t(i)"),
        Cancellation::default(),
    )?;
    let mut short = backend.query(
        rowglide_core::Query::sql(source.id, "SELECT id FROM current_file"),
        Cancellation::default(),
    )?;
    let batch = short.next_batch()?.ok_or("Missing short batch")?;
    assert_eq!(batch.num_rows(), 1);
    let other = backend.query(
        rowglide_core::Query::sql(source.id, "SELECT i FROM range(100000000) t(i)"),
        Cancellation::default(),
    )?;
    drop(short);
    // Both SQL lanes are busy; Browse uses the reserved slot instead of waiting.
    let mut browse = backend.query(
        rowglide_core::BrowseQuery {
            source: source.id,
            schema_revision: source.schema_revision,
            limit: Some(10),
            ..Default::default()
        }
        .into(),
        Cancellation::default(),
    )?;
    let batch = browse.next_batch()?.ok_or("Missing Browse batch")?;
    assert_eq!(batch.num_rows(), 1);
    drop(browse);
    drop(other);
    drop(long);
    Ok(())
}

/// Required lists can contain nullable items and nullable lists can require their items.
#[test]
fn list_nullability_is_independent_of_element_nullability() -> Result<(), Box<dyn Error>> {
    use arrow_schema::{Field, Schema};
    use parquet::arrow::ArrowWriter;
    use std::sync::Arc;

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("declared.parquet");
    let schema = Schema::new(
        [false, true]
            .into_iter()
            .map(|optional| {
                Field::new(
                    if optional { "optional" } else { "required" },
                    DataType::List(Field::new("element", DataType::Utf8, !optional).into()),
                    optional,
                )
            })
            .collect::<Vec<_>>(),
    );
    ArrowWriter::try_new(fs::File::create(&path)?, Arc::new(schema), None)?.close()?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let page = backend.schema_details(source.id, Cancellation::default())?;
    assert_eq!(page.len(), 2);
    for (row, optional) in page.iter().zip([false, true]) {
        assert_eq!(row.field.is_nullable(), optional);
        let DataType::List(element) = row.field.data_type() else {
            return Err("Expected a logical list".into());
        };
        assert_eq!(element.is_nullable(), !optional);
    }
    Ok(())
}

/// Distinct logical types can share the same physical integer width; annotated
/// and fixed-length fields retain the footer parameters even in a file with no rows.
#[test]
fn original_types_include_map_children() -> Result<(), Box<dyn Error>> {
    use arrow_schema::{Field, Schema};
    use parquet::arrow::ArrowWriter;
    use std::sync::Arc;

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("types.parquet");
    let fields = [
        ("i", DataType::Int32),
        ("u", DataType::UInt16),
        ("s", DataType::Utf8),
        ("d", DataType::Decimal128(9, 2)),
        ("bytes", DataType::FixedSizeBinary(5)),
        (
            "map",
            DataType::Map(
                Field::new(
                    "entries",
                    DataType::Struct(
                        vec![
                            Field::new("key", DataType::Utf8, false),
                            Field::new("value", DataType::Int64, true),
                        ]
                        .into(),
                    ),
                    false,
                )
                .into(),
                false,
            ),
        ),
    ];
    let schema = Schema::new(fields.map(|(name, ty)| Field::new(name, ty, true)).to_vec());
    ArrowWriter::try_new(fs::File::create(&path)?, Arc::new(schema), None)?.close()?;
    let backend = DuckDbBackend::default();
    let source = backend.open(&path, Cancellation::default())?;
    let rows = backend.schema_details(source.id, Cancellation::default())?;
    let labels: Vec<_> = rows
        .iter()
        .map(|row| row.original_type.as_deref())
        .collect();
    assert_eq!(
        labels,
        [
            "INT32",
            "INT32 (INTEGER(16,false))",
            "BYTE_ARRAY (STRING)",
            "INT32 (DECIMAL(9,2))",
            "FIXED_LEN_BYTE_ARRAY(5)",
            "GROUP (MAP)",
            "BYTE_ARRAY (STRING)",
            "INT64"
        ]
        .map(Some)
    );
    Ok(())
}
