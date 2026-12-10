//! Writing complete query results to files with DuckDB `COPY … TO`.
//!
//! The engine streams the result straight into the file, so exports are bounded by
//! neither the SQL result cache nor Browse pages. Output goes to a temporary file in
//! the destination folder and replaces the destination by rename only after the copy
//! succeeded, so the destination never holds a partial file.

use super::{
    database::Database,
    engine::{self, FileSource},
    reader, sql,
    stream::Interrupt,
};
use crate::{Cancellation, ExportFormat, Query, QueryError, RequestError};
use duckdb::params_from_iter;
use std::path::Path;

/// Connection variable naming the temporary output file, so the path is bound rather
/// than spliced into SQL text.
const OUTPUT: &str = "rowglide_export";

/// Write the complete result of `query` over `file` to `path` and return the rows written.
///
/// Runs on the calling thread under the engine's SQL lane, since an export can take
/// as long as a SQL stream. Registers the source in a private session, builds the
/// statement with `sql::export`, copies into a temporary file beside `path` and renames
/// it over `path` once the copy finished and the source is still unchanged. A `path`
/// naming a file the source reads is refused with `RequestError::ExportOverwritesSource`,
/// and one inside a dataset source's folder with `RequestError::ExportIntoDataset`,
/// before anything is written. Engine
/// failures are classified like scan failures; cancellation interrupts DuckDB and
/// returns `QueryError::Cancelled`. Every failure removes the temporary file.
pub(super) fn run(
    file: &FileSource,
    query: &Query,
    path: &Path,
    format: ExportFormat,
    cancel: &Cancellation,
    gate: &engine::Gate,
    database: &Database,
) -> Result<u64, QueryError> {
    let result = copy(file, query, path, format, cancel, gate, database);
    match result {
        Err(_) if cancel.check().is_err() => Err(QueryError::Cancelled),
        Err(error) => Err(engine::classify(
            error,
            &file.target,
            file.info.format,
            engine::Stage::Scan,
        )),
        Ok(rows) => Ok(rows),
    }
}

/// Perform the export without classifying its errors; see `run`.
fn copy(
    file: &FileSource,
    query: &Query,
    path: &Path,
    format: ExportFormat,
    cancel: &Cancellation,
    gate: &engine::Gate,
    database: &Database,
) -> Result<u64, QueryError> {
    if let Ok(destination) = path.canonicalize()
        && file.target.contains(&destination)
    {
        return Err(RequestError::ExportOverwritesSource.into());
    }
    let _guard = engine::lock_engine(gate, engine::Work::Sql, cancel)?;
    file.ensure_current()?;
    let statement = sql::export(query, &file.info.schema, &file.browse_source())?;
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    // Any new file in a dataset folder changes the dataset the export reads.
    if let (Some(parts), Ok(folder)) = (file.target.parts(), folder.canonicalize())
        && folder.starts_with(&parts.root)
    {
        return Err(RequestError::ExportIntoDataset.into());
    }
    let temporary = tempfile::Builder::new()
        .prefix(".rowglide-export-")
        .suffix(".part")
        .tempfile_in(folder)
        .map_err(QueryError::Export)?
        .into_temp_path();
    let output = temporary.to_str().ok_or(RequestError::NonUtf8Path)?;
    let session = database.connect()?;
    let conn = &session.conn;
    let _interrupt = Interrupt::new(conn, cancel.clone())?;
    reader::register(
        conn,
        &file.target,
        file.info.format,
        file.csv.as_ref(),
        file.json,
        file.columns.as_deref(),
    )?;
    conn.execute(&format!("SET VARIABLE {OUTPUT} = ?"), [output])?;
    cancel.check()?;
    let copy = format!(
        "COPY ({}) TO (getvariable('{OUTPUT}')) ({})",
        statement.sql,
        options(format, path)
    );
    let rows = conn
        .prepare(&copy)?
        .execute(params_from_iter(statement.params.iter()))?;
    cancel.check()?;
    file.ensure_current()?;
    temporary
        .persist(path)
        .map_err(|error| QueryError::Export(error.error))?;
    Ok(u64::try_from(rows).unwrap_or(u64::MAX))
}

/// DuckDB `COPY` options for `format`.
///
/// CSV gets a header row. Parquet is Zstandard-compressed. Text formats are
/// compressed only when `path` ends in `.gz` or `.zst`, because the temporary file's
/// own name would hide the extension DuckDB normally infers compression from.
fn options(format: ExportFormat, path: &Path) -> String {
    let compression = match path.extension().and_then(|extension| extension.to_str()) {
        Some(extension) if extension.eq_ignore_ascii_case("gz") => "gzip",
        Some(extension) if extension.eq_ignore_ascii_case("zst") => "zstd",
        _ => "none",
    };
    match format {
        ExportFormat::Csv => format!("FORMAT csv, HEADER true, COMPRESSION {compression}"),
        ExportFormat::JsonLines => format!("FORMAT json, COMPRESSION {compression}"),
        ExportFormat::Parquet => "FORMAT parquet, COMPRESSION zstd".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::options;
    use crate::ExportFormat;
    use std::path::Path;

    /// Text compression follows the destination's extension; Parquet always uses zstd.
    #[test]
    fn compression_follows_destination() {
        assert_eq!(
            options(ExportFormat::Csv, Path::new("a/b.csv")),
            "FORMAT csv, HEADER true, COMPRESSION none"
        );
        assert_eq!(
            options(ExportFormat::JsonLines, Path::new("b.jsonl.GZ")),
            "FORMAT json, COMPRESSION gzip"
        );
        assert_eq!(
            options(ExportFormat::Csv, Path::new("b.csv.zst")),
            "FORMAT csv, HEADER true, COMPRESSION zstd"
        );
        assert_eq!(
            options(ExportFormat::Parquet, Path::new("b.parquet.gz")),
            "FORMAT parquet, COMPRESSION zstd"
        );
    }
}
