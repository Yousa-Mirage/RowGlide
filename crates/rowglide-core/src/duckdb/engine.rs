//! Local-file registry and resource-limited DuckDB connections.

use super::{database::Database, freshness::SourceStamp, parquet, sql, stream};
use crate::{
    Backend, BatchCursor, Cancellation, DatasetError, FileProblem, Query, QueryError, RequestError,
    Source, SourceFormat,
    dataset::{self, Parts},
};
use duckdb::Connection;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::sync::{Semaphore, SemaphorePermit};

/// What a registered source reads on every scan.
#[derive(Clone, Debug)]
pub(super) enum Target {
    /// One CSV or Parquet file at its canonical path.
    File(PathBuf),
    /// Parquet parts enumerated when the folder was opened or last reloaded. Scans read
    /// exactly this snapshot; parts added later are only picked up by a reload.
    Dataset(Arc<Parts>),
}

impl Target {
    /// Resolve a canonical path into a target and its reader format.
    ///
    /// Folders are enumerated as Parquet datasets (blocking filesystem I/O, checking
    /// `cancel` per folder); files need a supported extension. Missing or unreadable
    /// paths become `Unreadable`; other kinds of entries are not regular files.
    fn resolve(path: &Path, cancel: &Cancellation) -> Result<(Self, SourceFormat), QueryError> {
        let metadata = std::fs::metadata(path).map_err(io_problem)?;
        if metadata.is_dir() {
            let parts = dataset::enumerate(path, cancel)?;
            return Ok((Self::Dataset(Arc::new(parts)), SourceFormat::Parquet));
        }
        if !metadata.is_file() {
            return Err(RequestError::NotAFile.into());
        }
        let format = SourceFormat::from_path(path).ok_or(RequestError::UnsupportedFormat)?;
        Ok((Self::File(path.to_owned()), format))
    }

    /// Files every scan reads, in order: the file itself or the sorted parts.
    pub(super) fn files(&self) -> &[PathBuf] {
        match self {
            Self::File(path) => std::slice::from_ref(path),
            Self::Dataset(parts) => &parts.files,
        }
    }

    /// Dataset parts, or `None` for a single file.
    pub(super) fn parts(&self) -> Option<&Parts> {
        match self {
            Self::File(_) => None,
            Self::Dataset(parts) => Some(parts),
        }
    }

    /// Stat every read file and, for datasets, every walked folder.
    fn stamp(&self) -> std::io::Result<SourceStamp> {
        let directories = self.parts().map_or(&[][..], |parts| &parts.directories);
        SourceStamp::read(self.files(), directories)
    }
}

/// Registered local file or dataset metadata, including the schema captured during
/// inspection.
///
/// The canonical path identifies duplicate registrations. `info.schema` is a snapshot;
/// queries reopen the files, so later external modifications are not isolated.
#[derive(Clone)]
pub(super) struct FileSource {
    /// Stable registry handle and display metadata returned to callers.
    pub(super) info: Source,
    /// Canonical file or dataset folder the user opened; reloads resolve it again.
    pub(super) path: PathBuf,
    /// Files every scan reads, captured at inspection.
    pub(super) target: Target,
    /// Selected top-level names for every subsequent scan; None exposes the full file.
    pub(super) columns: Option<Arc<[String]>>,
    /// Whether Browse reads the Parquet reader directly and breaks sort ties by file
    /// position; decided at inspection from the full schema.
    file_position: bool,
    /// Metadata baseline of every read file (and dataset folder) before inspection.
    stamp: SourceStamp,
    /// Shared with running workers; a detected change requires explicit reload.
    changed: Arc<AtomicBool>,
}

impl FileSource {
    /// Compare filesystem metadata without the engine gate, latching any failure or change.
    pub(super) fn changed(&self) -> bool {
        if self
            .target
            .stamp()
            .map_or(true, |stamp| stamp != self.stamp)
        {
            self.changed.store(true, Ordering::Relaxed);
        }
        self.changed.load(Ordering::Relaxed)
    }

    /// Relation and tie-break for Browse queries, valid after `register` bound the paths.
    ///
    /// Parquet sources without conflicting column names read `read_parquet` directly so
    /// its virtual position columns are available; other sources read `current_file`.
    pub(super) fn browse_source(&self) -> sql::BrowseSource {
        if !self.file_position {
            return sql::BrowseSource::view();
        }
        sql::BrowseSource {
            relation: format!(
                "SELECT {} FROM {}",
                projection(self.columns.as_deref()),
                reader(&self.target, self.info.format)
            ),
            tie_break: sql::TieBreak::FilePosition,
        }
    }

    /// Reject reads of a changed source. This is a best-effort check, not a file lock.
    pub(super) fn ensure_current(&self) -> Result<(), QueryError> {
        if self.changed() {
            Err(QueryError::SourceChanged)
        } else {
            Ok(())
        }
    }
}

/// Number of engine operations (inspection or query) allowed to run at once.
///
/// Memory, threads and spill space are global to the shared database, so concurrency
/// does not multiply budgets. Two slots let SQL in different tabs run side by side; the
/// third is reserved for short work (see `SQL_SLOTS`).
const ENGINE_SLOTS: usize = 3;

/// Slots that SQL result streams may hold at once.
///
/// SQL streams can run for minutes, and a hidden tab keeps its SQL running. Keeping
/// this below `ENGINE_SLOTS` leaves a slot for opening files, listing columns and
/// Browse pages, so background SQL can never block them.
const SQL_SLOTS: usize = ENGINE_SLOTS - 1;

/// Which admission lane an engine operation uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Work {
    /// Bounded interactive work: inspection, column listing and Browse pages.
    Short,
    /// A user SQL stream whose duration and result size are unbounded.
    Sql,
}

/// FIFO engine admission shared by every operation of one backend.
pub(super) struct Gate {
    /// All engine operations; bounds concurrency to `ENGINE_SLOTS`.
    slots: Semaphore,
    /// Taken by SQL streams before a slot; bounds them to `SQL_SLOTS`.
    sql: Semaphore,
}

impl Default for Gate {
    /// Create a gate with `ENGINE_SLOTS` slots, of which `SQL_SLOTS` may run SQL.
    fn default() -> Self {
        Self {
            slots: Semaphore::new(ENGINE_SLOTS),
            sql: Semaphore::new(SQL_SLOTS),
        }
    }
}

/// Permits for one admitted engine operation; dropping it frees the slot and lane.
///
/// Field order matters: the slot is released before the SQL lane, so a queued short
/// operation is admitted before the next SQL stream claims the slot.
pub(super) struct Admission<'a> {
    /// The engine slot held for the operation's whole duration.
    _slot: SemaphorePermit<'a>,
    /// The SQL lane, held only by `Work::Sql`.
    _sql: Option<SemaphorePermit<'a>>,
}

/// Local-file registry and DuckDB query backend over one shared database.
///
/// Every operation uses its own connection to a shared in-memory database whose memory,
/// thread and spill budgets are global. A small engine gate bounds concurrent operations.
/// Queries scan the source file directly; the registry holds neither result buffers nor
/// live GUI objects.
pub struct DuckDbBackend {
    /// Stable source slots; closed entries are empty and IDs are never reused.
    files: Mutex<Vec<Option<FileSource>>>,
    /// Bounds concurrent operations, reserving a slot for short work, in FIFO order.
    gate: Arc<Gate>,
    /// Lazily opened shared database; query workers keep it alive while they run.
    database: Arc<Database>,
}

impl Default for DuckDbBackend {
    /// Create an empty registry; the database opens on the first engine operation.
    fn default() -> Self {
        Self {
            files: Mutex::new(Vec::new()),
            gate: Arc::new(Gate::default()),
            database: Arc::new(Database::default()),
        }
    }
}

impl DuckDbBackend {
    /// Inspect a stable file or dataset folder under the engine gate and atomically
    /// register or replace it.
    ///
    /// Folders are enumerated and schema-checked before registration, and enumerated
    /// again afterwards so parts added meanwhile report `SourceChanged`. Reload failures
    /// preserve the prior descriptor, including its latched change flag.
    fn inspect(
        &self,
        path: &Path,
        cancel: Cancellation,
        replacing: Option<usize>,
        columns: Option<Arc<[String]>>,
    ) -> Result<Source, QueryError> {
        cancel.check()?;
        let path = if replacing.is_some() {
            path.to_owned()
        } else {
            canonical(path)?
        };
        // A reloaded source that disappeared is reported as missing by `resolve`.
        let (target, format) = Target::resolve(&path, &cancel)?;
        if let Some(file) = self
            .registry()?
            .iter()
            .flatten()
            .find(|file| file.path == path && replacing != Some(file.info.id))
        {
            return Ok(file.info.clone());
        }
        let _guard = lock_engine(&self.gate, Work::Short, &cancel)?;
        let stamp = target.stamp()?;
        let session = self.database.connect()?;
        let conn = &session.conn;
        let _interrupt = stream::Interrupt::new(conn, cancel.clone())?;
        let schema = read_schema(conn, &target, format)?;
        let file_position = orders_by_file_position(format, &schema);
        let (rows, parquet) = match format {
            SourceFormat::Parquet => {
                let (rows, summary) = parquet::summary(conn, schema.fields().len())?;
                (Some(rows), Some(summary))
            }
            SourceFormat::Csv => (None, None),
        };
        let schema = if let Some(names) = &columns {
            if names.is_empty() {
                return Err(QueryError::from(RequestError::NoColumnsSelected));
            }
            let mut seen = std::collections::HashSet::new();
            let indices = names
                .iter()
                .map(|name| {
                    let index = schema
                        .index_of(name)
                        .map_err(|_| RequestError::InvalidColumn(name.clone()))?;
                    if !seen.insert(index) {
                        return Err(RequestError::InvalidColumn(name.clone()).into());
                    }
                    Ok(index)
                })
                .collect::<Result<Vec<_>, QueryError>>()?;
            Arc::new(schema.project(&indices)?)
        } else {
            schema
        };
        cancel.check()?;
        if target.stamp()? != stamp {
            return Err(QueryError::SourceChanged);
        }
        // Parts added between enumeration and stamping leave no trace in the stamp.
        if let Some(parts) = target.parts()
            && dataset::enumerate(&path, &cancel)?.files != parts.files
        {
            return Err(QueryError::SourceChanged);
        }
        let mut files = self.registry()?;
        if replacing.is_some_and(|id| files.get(id).is_none_or(Option::is_none)) {
            return Err(QueryError::from(RequestError::SourceUnavailable));
        }
        if let Some(file) = files
            .iter()
            .flatten()
            .find(|file| file.path == path && replacing != Some(file.info.id))
        {
            return Ok(file.info.clone());
        }
        let info = Source {
            id: replacing.unwrap_or(files.len()),
            schema,
            schema_revision: replacing
                .and_then(|id| files[id].as_ref())
                .map_or(0, |old| old.info.schema_revision + 1),
            name: path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            ),
            path: Some(path.clone()),
            format,
            rows,
            parquet,
            dataset: target.parts().map(Parts::summary),
        };
        let file = Some(FileSource {
            info: info.clone(),
            path,
            target,
            columns,
            file_position,
            stamp,
            changed: Arc::new(AtomicBool::new(false)),
        });
        if let Some(id) = replacing {
            if let Some(old) = &files[id] {
                old.changed.store(true, Ordering::Relaxed);
            }
            files[id] = file;
        } else {
            files.push(file);
        }
        Ok(info)
    }

    /// Lock the file registry, reporting poison without retaining a borrowed lock guard.
    /// Typed I/O and engine errors bypass this boundary and propagate unchanged.
    fn registry(&self) -> Result<MutexGuard<'_, Vec<Option<FileSource>>>, QueryError> {
        self.files
            .lock()
            .map_err(|_| QueryError::Internal("File registry lock was poisoned".into()))
    }
}

/// Bind `files` as the connection-local `source_paths` VARCHAR list.
///
/// The list travels as one parameter, never as SQL text: paths are joined with NUL,
/// which no platform allows in a path, and split again by the built-in `string_split`.
/// They are read as literal paths; unlike a glob, `[`, `*` and `?` have no meaning.
fn bind_paths(conn: &Connection, files: &[PathBuf]) -> Result<(), QueryError> {
    let paths = files
        .iter()
        .map(|file| file.to_str().ok_or(RequestError::NonUtf8Path))
        .collect::<Result<Vec<_>, _>>()?;
    conn.execute(
        "SET VARIABLE source_paths = string_split(?, chr(0))",
        [paths.join("\0")],
    )?;
    Ok(())
}

/// Expose a file or dataset as the connection-local `current_file` view.
///
/// Binds the UTF-8 paths through a DuckDB variable rather than SQL interpolation, then
/// defines the view over `reader` with the `projection` of `columns`. Returns errors for
/// non-UTF-8 paths or reader/view setup.
pub(super) fn register(
    conn: &Connection,
    target: &Target,
    format: SourceFormat,
    columns: Option<&[String]>,
) -> Result<(), QueryError> {
    bind_paths(conn, target.files())?;
    Ok(conn.execute_batch(&format!(
        "CREATE TEMP VIEW current_file AS SELECT {} FROM {}",
        projection(columns),
        reader(target, format)
    ))?)
}

/// Select list for the registered columns: `*`, or each chosen top-level name in the
/// given order, quoted as an identifier.
fn projection(columns: Option<&[String]>) -> String {
    columns.map_or_else(
        || "*".to_owned(),
        |names| {
            names
                .iter()
                .map(|name| sql::identifier(name))
                .collect::<Vec<_>>()
                .join(", ")
        },
    )
}

/// Table function reading the bound `source_paths` list.
///
/// Parquet uses `read_parquet`, with Hive partition columns only for partitioned
/// datasets; CSV uses bounded automatic inference over the first 20,480 rows.
fn reader(target: &Target, format: SourceFormat) -> String {
    match format {
        SourceFormat::Parquet => {
            let hive = target
                .parts()
                .is_some_and(|parts| !parts.partitions.is_empty());
            format!("read_parquet(getvariable('source_paths'), hive_partitioning = {hive})")
        }
        SourceFormat::Csv => "read_csv(getvariable('source_paths'), sample_size=20480)".into(),
    }
}

/// Whether Browse can order equal sort keys by the Parquet reader's virtual
/// `file_index` / `file_row_number` columns.
///
/// Requires Parquet and that no column of the full (unprojected) `schema` uses either
/// name: DuckDB resolves names case-insensitively and a real column, even one left out
/// of a column selection, shadows the virtual one.
fn orders_by_file_position(format: SourceFormat, schema: &arrow_schema::Schema) -> bool {
    format == SourceFormat::Parquet
        && !schema.fields().iter().any(|field| {
            ["file_index", "file_row_number"]
                .iter()
                .any(|name| field.name().eq_ignore_ascii_case(name))
        })
}

/// Canonicalize a user-supplied path, classifying missing or unreadable paths.
fn canonical(path: &Path) -> Result<PathBuf, QueryError> {
    path.canonicalize().map_err(io_problem)
}

/// Classify a path lookup failure; kinds other than missing or denied stay `Io`.
fn io_problem(error: std::io::Error) -> QueryError {
    let problem = match error.kind() {
        std::io::ErrorKind::NotFound => FileProblem::NotFound,
        std::io::ErrorKind::PermissionDenied => FileProblem::PermissionDenied,
        _ => return QueryError::Io(error),
    };
    QueryError::Unreadable {
        problem,
        source: Box::new(error),
    }
}

/// Register `target` as `current_file` and read its schema without fetching rows.
///
/// Datasets with several parts must first pass `check_schemas`. Recognized engine
/// failures (not Parquet, encrypted, corrupt footer, non-UTF-8 or undetectable CSV,
/// permission denied) become `QueryError::Unreadable` with the engine error kept as
/// `source`, wrapped with the failing part for datasets; other failures, including
/// cancellation, pass through unchanged.
fn read_schema(
    conn: &Connection,
    target: &Target,
    format: SourceFormat,
) -> Result<arrow_schema::SchemaRef, QueryError> {
    let read = || -> Result<arrow_schema::SchemaRef, QueryError> {
        register(conn, target, format, None)?;
        if let Some(parts) = target.parts().filter(|parts| parts.files.len() > 1) {
            check_schemas(conn, parts)?;
        }
        let mut statement = conn.prepare("SELECT * FROM current_file LIMIT 0")?;
        Ok(statement.stream_arrow([])?.get_schema())
    };
    read().map_err(|error| classify(error, target, format, Stage::Inspect))
}

/// What the engine was doing when it failed, which decides what an ambiguous
/// diagnostic means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    /// Opening or reloading: only footers, schemas and the CSV sample have been read.
    Inspect,
    /// Running a Browse or SQL query: data pages and every CSV row are read. The
    /// footer passed inspection and the source is unchanged, so a bare decoding
    /// failure here concerns data pages.
    Scan,
}

/// Name the cause of an engine failure and, for datasets, the part it occurred in.
///
/// Only `QueryError::Engine` is reclassified, using `stage` to interpret ambiguous
/// messages; the part is found by its absolute path in the engine message (the longest
/// match wins) and reported relative to the folder. Unrecognized messages keep the raw
/// engine error, so SQL mistakes in user queries pass through unchanged.
pub(super) fn classify(
    error: QueryError,
    target: &Target,
    format: SourceFormat,
    stage: Stage,
) -> QueryError {
    let QueryError::Engine(source) = error else {
        return error;
    };
    let message = source.to_string();
    let error = match file_problem(&message, format, stage) {
        Some(problem) => QueryError::Unreadable { problem, source },
        None => QueryError::Engine(source),
    };
    let Some(parts) = target.parts() else {
        return error;
    };
    let part = parts
        .files
        .iter()
        .filter(|file| file.to_str().is_some_and(|file| message.contains(file)))
        .max_by_key(|file| file.as_os_str().len());
    match part {
        Some(part) => DatasetError::Part {
            part: parts.relative(part),
            source: Box::new(error),
        }
        .into(),
        None => error,
    }
}

/// Require every part to match the first part's schema, or report the first that differs.
///
/// Compares each part's top-level column names, order and DuckDB logical types from its
/// footer (`parquet_schema` over the bound `source_paths`), so physical encodings that
/// read identically, such as legacy list layouts, still match. Nullability is ignored.
/// Rows stream file by file; memory holds one signature per distinct schema plus one
/// index per part.
fn check_schemas(conn: &Connection, parts: &Parts) -> Result<(), QueryError> {
    /// Record `columns` as `file`'s signature, reusing an equal earlier signature.
    fn record(
        signatures: &mut Vec<Vec<(String, Option<String>)>>,
        by_file: &mut std::collections::HashMap<String, usize>,
        file: String,
        columns: Vec<(String, Option<String>)>,
    ) {
        let index = signatures
            .iter()
            .position(|signature| *signature == columns)
            .unwrap_or_else(|| {
                signatures.push(columns);
                signatures.len() - 1
            });
        by_file.insert(file, index);
    }

    let mut statement = conn.prepare(
        "SELECT file_name, num_children, name, duckdb_type \
         FROM parquet_schema(getvariable('source_paths')) ORDER BY file_name, column_id",
    )?;
    let mut rows = statement.query([])?;
    let mut signatures = Vec::new();
    let mut by_file = std::collections::HashMap::new();
    let mut file = String::new();
    let mut columns = Vec::new();
    // Remaining children of each open group in the pre-order walk; the root is first.
    let mut open: Vec<i64> = Vec::new();
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let children: Option<i64> = row.get(1)?;
        if name != file {
            if !file.is_empty() {
                record(
                    &mut signatures,
                    &mut by_file,
                    std::mem::take(&mut file),
                    std::mem::take(&mut columns),
                );
            }
            // Each file's first element is its schema root, whose name varies by writer.
            file = name;
            open = vec![children.unwrap_or(0)];
            continue;
        }
        let top_level = open.len() == 1;
        if let Some(remaining) = open.last_mut() {
            *remaining -= 1;
        }
        if top_level {
            columns.push((row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?));
        }
        if let Some(children) = children.filter(|children| *children > 0) {
            open.push(children);
        }
        while open.len() > 1 && open.last() == Some(&0) {
            open.pop();
        }
    }
    if !file.is_empty() {
        record(&mut signatures, &mut by_file, file, columns);
    }
    let signature = |file: &PathBuf| file.to_str().and_then(|file| by_file.get(file));
    let reference = &parts.files[0];
    let expected = signature(reference);
    match parts.files.iter().find(|file| signature(file) != expected) {
        Some(part) => Err(DatasetError::SchemaMismatch {
            part: parts.relative(part),
            reference: parts.relative(reference),
        }
        .into()),
        None => Ok(()),
    }
}

/// Recognize a DuckDB reader diagnostic for a file of `format` raised during `stage`.
///
/// Matches only the stable leading message DuckDB emits for each condition; any other
/// text returns `None` so the caller keeps the raw engine error. DuckDB reports a bare
/// "Invalid Error" for damaged Thrift structures: footers while inspecting, page headers
/// while scanning.
fn file_problem(message: &str, format: SourceFormat, stage: Stage) -> Option<FileProblem> {
    let first = message.lines().next().unwrap_or_default();
    if first.contains("Permission denied") {
        return Some(FileProblem::PermissionDenied);
    }
    if format == SourceFormat::Csv
        && !message.contains("not utf-8 encoded")
        && let Some(line) = csv_line(first)
    {
        return Some(if message.contains("Expected Number of Columns") {
            FileProblem::CsvColumns { line }
        } else if first.starts_with("Conversion Error:") {
            FileProblem::CsvValue { line }
        } else {
            FileProblem::CsvRow { line }
        });
    }
    match format {
        SourceFormat::Parquet if first.contains("is encrypted") => Some(FileProblem::Encrypted),
        SourceFormat::Parquet
            if first.contains("too small to be a Parquet file")
                || first.contains("No magic bytes found") =>
        {
            Some(FileProblem::NotParquet)
        }
        // Compressed pages report "<codec> decompression failure" (case varies by codec);
        // checksum and size checks report "Data Corruption Error".
        SourceFormat::Parquet
            if first.to_ascii_lowercase().contains("decompression failure")
                || first.starts_with("Data Corruption Error:")
                || first.contains("Invalid string encoding found in Parquet file") =>
        {
            Some(FileProblem::CorruptData)
        }
        SourceFormat::Parquet if first.starts_with("Invalid Error:") => Some(match stage {
            Stage::Inspect => FileProblem::CorruptParquet,
            Stage::Scan => FileProblem::CorruptData,
        }),
        SourceFormat::Csv if message.contains("not utf-8 encoded") => Some(FileProblem::NotUtf8),
        SourceFormat::Csv if first.contains("Error when sniffing file") => {
            Some(FileProblem::CsvLayout)
        }
        _ => None,
    }
}

/// Extract the 1-based line number from a DuckDB "CSV Error on Line: N" diagnostic.
fn csv_line(first: &str) -> Option<u64> {
    let (_, rest) = first.split_once("CSV Error on Line: ")?;
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .map_or(rest, |end| &rest[..end]);
    digits.parse().ok()
}

/// Await FIFO engine admission or cancellation without opening a connection while queued.
/// A cancellation observed alongside acquisition wins, and drops any acquired permit.
/// Inspection, column listing and query execution share the same `ENGINE_SLOTS` permits.
async fn acquire_engine<'a>(
    gate: &'a Semaphore,
    cancel: &Cancellation,
) -> Result<SemaphorePermit<'a>, QueryError> {
    let permit = cancel
        .until_cancelled(gate.acquire())
        .await?
        .map_err(|_| QueryError::Internal("Engine admission queue closed".into()))?;
    cancel.check()?;
    Ok(permit)
}

/// Admit `work` through the SQL lane (for `Work::Sql`) and then an engine slot.
///
/// SQL waits for its lane before queuing for a slot, so at most `SQL_SLOTS` slots are
/// ever held by SQL and short work always has one. Cancellation while queued at either
/// step returns `QueryError::Cancelled` and releases anything already acquired.
async fn admit<'a>(
    gate: &'a Gate,
    work: Work,
    cancel: &Cancellation,
) -> Result<Admission<'a>, QueryError> {
    let sql = match work {
        Work::Short => None,
        Work::Sql => Some(acquire_engine(&gate.sql, cancel).await?),
    };
    let slot = acquire_engine(&gate.slots, cancel).await?;
    Ok(Admission {
        _slot: slot,
        _sql: sql,
    })
}

/// Bridge the synchronous backend contract to event-driven engine admission.
/// Call only from existing background workers: the thread parks while Tokio's
/// semaphore awaits a permit or cancellation; no timer or Tokio runtime is needed.
pub(super) fn lock_engine<'a>(
    gate: &'a Gate,
    work: Work,
    cancel: &Cancellation,
) -> Result<Admission<'a>, QueryError> {
    futures_lite::future::block_on(admit(gate, work, cancel))
}

impl Backend for DuckDbBackend {
    /// Clone the registered-source metadata under the registry lock.
    ///
    /// Returns an empty snapshot if the registry mutex is poisoned; no file inspection
    /// or query execution is performed here.
    fn sources(&self) -> Vec<Source> {
        self.files.lock().map_or_else(
            |_| vec![],
            |files| {
                files
                    .iter()
                    .flatten()
                    .map(|file| file.info.clone())
                    .collect()
            },
        )
    }

    /// Canonicalize, validate and inspect a CSV/Parquet file or a Parquet dataset folder
    /// before registering it.
    ///
    /// Duplicate canonical paths reuse their existing ID. New sources are inspected under
    /// the engine gate using a zero-row query to obtain schema without counting rows.
    /// The registry is checked again before insertion to handle concurrent opens.
    /// Errors include unsupported formats, missing files, invalid dataset layouts or
    /// schemas, cancellation and DuckDB inspection failures. Parquet totals come from the
    /// footers (summed over parts); CSV totals remain unknown.
    fn open(&self, path: &Path, cancel: Cancellation) -> Result<Source, QueryError> {
        self.inspect(path, cancel, None, None)
    }

    /// Read top-level names under the engine gate without registering the file or folder.
    ///
    /// Uses the same reader and view as `open`, so duplicate or unusual names match the
    /// columns `open_columns` will later resolve. Errors for unsupported formats,
    /// missing files, cancellation and reader failures.
    fn columns(&self, path: &Path, cancel: &Cancellation) -> Result<Vec<String>, QueryError> {
        cancel.check()?;
        let path = canonical(path)?;
        let (target, format) = Target::resolve(&path, cancel)?;
        let _guard = lock_engine(&self.gate, Work::Short, cancel)?;
        let session = self.database.connect()?;
        let conn = &session.conn;
        let _interrupt = stream::Interrupt::new(conn, cancel.clone())?;
        let schema = read_schema(conn, &target, format)?;
        cancel.check()?;
        Ok(schema.fields().iter().map(|f| f.name().clone()).collect())
    }

    /// Validate selected names against fresh metadata before publishing the projected source.
    /// A new file is registered under a new ID; an open file keeps its ID and is replaced.
    fn open_columns(
        &self,
        path: &Path,
        columns: Vec<String>,
        cancel: Cancellation,
    ) -> Result<Source, QueryError> {
        let canonical = canonical(path)?;
        let existing = self
            .registry()?
            .iter()
            .flatten()
            .find(|file| file.path == canonical)
            .map(|file| file.info.id);
        self.inspect(&canonical, cancel, existing, Some(columns.into()))
    }

    /// Check the registered fingerprint without blocking on DuckDB execution.
    fn source_changed(&self, source: usize) -> Result<bool, QueryError> {
        let file = self.registry()?.get(source).and_then(Clone::clone);
        Ok(file.is_some_and(|file| file.changed()))
    }

    /// Inspect into a fresh descriptor; commit only if the old source remains registered.
    fn reload(&self, source: usize, cancel: Cancellation) -> Result<Source, QueryError> {
        let file = self
            .registry()?
            .get(source)
            .and_then(Clone::clone)
            .ok_or_else(|| QueryError::from(RequestError::SourceUnavailable))?;
        self.inspect(&file.path, cancel, Some(source), file.columns)
    }

    /// Remove registry metadata without taking the engine gate or touching the file.
    /// Existing workers own cloned source descriptors; their cancellation is independent.
    /// Slots are not reused, so late work cannot resolve an old ID to a newly opened file.
    fn close(&self, source: usize) -> Result<(), QueryError> {
        if let Some(slot) = self.registry()?.get_mut(source) {
            *slot = None;
        }
        Ok(())
    }

    /// Decode the bounded footer schema without waiting for running data queries.
    /// Uses its own cancellation token and footer reader, so detail failures do not replace
    /// user data. Fingerprint checks reject details from an externally changed source.
    fn schema_details(
        &self,
        source: usize,
        cancel: Cancellation,
    ) -> Result<Vec<crate::SchemaRow>, QueryError> {
        cancel.check()?;
        let file = self
            .registry()?
            .get(source)
            .and_then(Clone::clone)
            .ok_or_else(|| QueryError::from(RequestError::SourceUnavailable))?;
        if file.info.parquet.is_none() {
            return Err(QueryError::from(RequestError::Unsupported(
                crate::Operation::Metadata,
            )));
        }
        // The footer is read with the Parquet reader, not DuckDB, so no engine slot is taken.
        // All parts of a dataset share one schema, so the first part's footer describes it.
        file.ensure_current()?;
        let first =
            file.target.files().first().ok_or_else(|| {
                QueryError::internal("Registered source has no files to describe")
            })?;
        let mut rows = parquet::schema(first, &cancel)?;
        // Hive partition columns live in folder names, not in any footer. They follow the
        // registered schema's column order, which can differ from folder nesting order.
        let partitions = file
            .target
            .parts()
            .map_or(&[][..], |parts| &parts.partitions);
        rows.extend(
            file.info
                .schema
                .fields()
                .iter()
                .filter(|field| partitions.contains(field.name()))
                .map(|field| crate::SchemaRow {
                    field: Arc::clone(field),
                    original_type: None,
                    depth: 0,
                    partition: true,
                }),
        );
        cancel.check()?;
        file.ensure_current()?;
        Ok(rows)
    }

    /// Resolve a registered source and start its background Arrow stream.
    ///
    /// Returns an error for cancellation, an unavailable source or stream startup
    /// failure. Startup waits for the result schema, so this method must run off the
    /// GUI thread even though execution owns a separate worker.
    fn query(
        &self,
        query: Query,
        cancel: Cancellation,
    ) -> Result<Box<dyn BatchCursor>, QueryError> {
        cancel.check()?;
        let file = self
            .registry()?
            .get(query.source())
            .and_then(Clone::clone)
            .ok_or_else(|| QueryError::from(RequestError::SourceUnavailable))?;
        if let Query::Browse(browse) = &query
            && browse.schema_revision != file.info.schema_revision
        {
            return Err(crate::FilterError::SchemaChanged.into());
        }
        stream::start(
            file,
            query,
            cancel,
            self.gate.clone(),
            self.database.clone(),
        )
    }
}

#[cfg(test)]
mod admission_tests {
    use super::{Gate, Work, acquire_engine, admit};
    use crate::{Cancellation, QueryError};
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    use tokio::sync::Semaphore;

    /// Queue order is FIFO, a cancelled head releases its place, and permits return on drop.
    #[test]
    fn queued_cancellation_preserves_fifo_and_permits() -> Result<(), QueryError> {
        let gate = Semaphore::new(1);
        let owner_cancel = Cancellation::default();
        let owner = futures_lite::future::block_on(acquire_engine(&gate, &owner_cancel))?;
        let cancelled = Cancellation::default();
        let later = Cancellation::default();
        let mut first = pin!(acquire_engine(&gate, &cancelled));
        let mut second = pin!(acquire_engine(&gate, &later));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        cancelled.cancel();
        assert!(matches!(
            first.as_mut().poll(&mut cx),
            Poll::Ready(Err(QueryError::Cancelled))
        ));
        assert!(second.as_mut().poll(&mut cx).is_pending());
        drop(owner);
        let next = futures_lite::future::block_on(second)?;
        assert_eq!(gate.available_permits(), 0);
        drop(next);
        assert_eq!(gate.available_permits(), 1);
        assert!(matches!(
            futures_lite::future::block_on(acquire_engine(&gate, &cancelled)),
            Err(QueryError::Cancelled)
        ));
        assert_eq!(gate.available_permits(), 1);
        Ok(())
    }

    /// SQL streams can never hold every slot: an extra SQL waits while short work still runs,
    /// and a SQL stream cancelled while queued for its lane leaves the gate unchanged.
    #[test]
    fn sql_streams_leave_a_slot_for_short_work() -> Result<(), QueryError> {
        let gate = Gate::default();
        let cancel = Cancellation::default();
        let mut running = (0..super::SQL_SLOTS)
            .map(|_| futures_lite::future::block_on(admit(&gate, Work::Sql, &cancel)))
            .collect::<Result<Vec<_>, _>>()?;
        let mut second = pin!(admit(&gate, Work::Sql, &cancel));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        // Short work is admitted at once although a SQL stream is queued.
        let short = futures_lite::future::block_on(admit(&gate, Work::Short, &cancel))?;
        drop(short);
        assert!(second.as_mut().poll(&mut cx).is_pending());

        let abandoned = Cancellation::default();
        let mut third = pin!(admit(&gate, Work::Sql, &abandoned));
        assert!(third.as_mut().poll(&mut cx).is_pending());
        abandoned.cancel();
        assert!(matches!(
            third.as_mut().poll(&mut cx),
            Poll::Ready(Err(QueryError::Cancelled))
        ));

        running.pop();
        drop(futures_lite::future::block_on(second)?);
        drop(running);
        assert_eq!(gate.slots.available_permits(), super::ENGINE_SLOTS);
        assert_eq!(gate.sql.available_permits(), super::SQL_SLOTS);
        Ok(())
    }

    /// An available permit is reserved for the oldest live waiter even if a newer one polls first.
    #[test]
    fn admission_does_not_overtake_older_waiter() -> Result<(), QueryError> {
        let gate = Semaphore::new(1);
        let cancel = Cancellation::default();
        let owner = futures_lite::future::block_on(acquire_engine(&gate, &cancel))?;
        let mut first = pin!(acquire_engine(&gate, &cancel));
        let mut second = pin!(acquire_engine(&gate, &cancel));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        drop(owner);
        assert!(second.as_mut().poll(&mut cx).is_pending());
        let first = futures_lite::future::block_on(first)?;
        assert!(second.as_mut().poll(&mut cx).is_pending());
        drop(first);
        drop(futures_lite::future::block_on(second)?);
        assert_eq!(gate.available_permits(), 1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Stage, csv_line, file_problem};
    use crate::{FileProblem, SourceFormat};

    /// Scan-time diagnostics captured from DuckDB map to stable problems; a bare
    /// "Invalid Error" means a damaged footer only while inspecting.
    #[test]
    fn diagnostics_map_to_problems_by_stage() {
        let parquet = |message, stage| file_problem(message, SourceFormat::Parquet, stage);
        for message in [
            "Invalid Input Error: Failed to read file \"a.parquet\": Snappy decompression failure",
            "Invalid Input Error: Failed to read file \"a.parquet\": ZSTD Decompression failure",
            "Data Corruption Error: Failed to read file \"a.parquet\": GZIP uncompressed data size mismatch",
            "Invalid Input Error: Invalid string encoding found in Parquet file \"a.parquet\": value is not valid UTF8!",
        ] {
            assert_eq!(
                parquet(message, Stage::Scan),
                Some(FileProblem::CorruptData),
                "{message}"
            );
        }
        let bare = "Invalid Error: Out of buffer";
        assert_eq!(parquet(bare, Stage::Scan), Some(FileProblem::CorruptData));
        assert_eq!(
            parquet(bare, Stage::Inspect),
            Some(FileProblem::CorruptParquet)
        );

        let csv = |message| file_problem(message, SourceFormat::Csv, Stage::Scan);
        assert_eq!(
            csv(
                "Invalid Input Error: CSV Error on Line: 7\nOriginal Line: 1,2,3\nExpected Number of Columns: 2 Found: 3"
            ),
            Some(FileProblem::CsvColumns { line: 7 })
        );
        assert_eq!(
            csv(
                "Conversion Error: CSV Error on Line: 8\nOriginal Line: oops,y\nError when converting column \"a\"."
            ),
            Some(FileProblem::CsvValue { line: 8 })
        );
        assert_eq!(
            csv("Invalid Input Error: CSV Error on Line: 9\nValue with unterminated quote found."),
            Some(FileProblem::CsvRow { line: 9 })
        );
        assert_eq!(
            csv(
                "Invalid Input Error: CSV Error on Line: 10\nInvalid unicode (byte sequence mismatch) detected. This file is not utf-8 encoded."
            ),
            Some(FileProblem::NotUtf8)
        );
        // User SQL mistakes are not file problems.
        assert_eq!(
            parquet(
                "Binder Error: Referenced column \"x\" not found in FROM clause!",
                Stage::Scan
            ),
            None
        );
        assert_eq!(
            csv("Conversion Error: Could not convert string 'a' to INT32"),
            None
        );
    }

    /// Line numbers are read from the leading digits after the marker only.
    #[test]
    fn csv_line_reads_reported_number() {
        assert_eq!(
            csv_line("Invalid Input Error: CSV Error on Line: 50002"),
            Some(50002)
        );
        assert_eq!(csv_line("CSV Error on Line: 12 (approx)"), Some(12));
        assert_eq!(csv_line("CSV Error on Line: unknown"), None);
        assert_eq!(csv_line("Binder Error: x"), None);
    }
}
