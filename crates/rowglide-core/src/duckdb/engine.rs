//! Local-file registry and resource-limited DuckDB connections.

use super::{
    database::{Database, EngineLimits},
    freshness::SourceStamp,
    parquet, sql, stream,
};
use crate::{
    Backend, BatchCursor, Cancellation, DatasetError, FileProblem, Operation, Query, QueryError,
    RequestError, Source, SourceEncoding, SourceFormat,
    dataset::{self, Parts},
    decoding::{self, Detection},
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
    /// One Parquet file, or one UTF-8 CSV, TSV or JSON Lines file, at its canonical path.
    File(PathBuf),
    /// A text file in another encoding, scanned through its UTF-8 copy. Changes are
    /// still detected on the original; the copy lives while any clone of it does.
    Converted {
        /// Canonical path of the file the user opened.
        original: PathBuf,
        /// UTF-8 conversion made when the file was inspected.
        copy: Arc<decoding::Copy>,
    },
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

    /// Files every scan reads, in order: the file itself, its UTF-8 copy or the sorted
    /// parts.
    pub(super) fn files(&self) -> &[PathBuf] {
        match self {
            Self::File(path) => std::slice::from_ref(path),
            Self::Converted { copy, .. } => std::slice::from_ref(copy.path()),
            Self::Dataset(parts) => &parts.files,
        }
    }

    /// Dataset parts, or `None` for a single file.
    pub(super) fn parts(&self) -> Option<&Parts> {
        match self {
            Self::File(_) | Self::Converted { .. } => None,
            Self::Dataset(parts) => Some(parts),
        }
    }

    /// Stat every read file and, for datasets, every walked folder. A converted file
    /// stats its original, not the copy.
    fn stamp(&self) -> std::io::Result<SourceStamp> {
        if let Self::Converted { original, .. } = self {
            return SourceStamp::read(std::slice::from_ref(original), &[]);
        }
        let directories = self.parts().map_or(&[][..], |parts| &parts.directories);
        SourceStamp::read(self.files(), directories)
    }

    /// Detect how scans read a text file, converting it to UTF-8 if needed.
    ///
    /// Parquet files and datasets pass through with no encoding. For CSV, TSV and
    /// JSON Lines the
    /// encoding is detected (see `decoding::detect`) from the bytes `detection` covers;
    /// files small enough to sniff whole are always detected from every byte. Valid
    /// UTF-8 is read in place; anything else is converted into a UTF-8 copy. A file with
    /// no text but whitespace fails with `FileProblem::EmptyText` here, before DuckDB
    /// would invent a `column0` for it. Blocking file I/O that may read the whole file;
    /// checks `cancel` between chunks.
    fn decode(
        self,
        format: SourceFormat,
        detection: Detection,
        cancel: &Cancellation,
    ) -> Result<(Self, Option<SourceEncoding>), QueryError> {
        let path = match self {
            Self::File(path) if format.is_text() => path,
            target => return Ok((target, None)),
        };
        let detection = if sniffs_whole(&path) {
            Detection::Whole
        } else {
            detection
        };
        let detected = decoding::detect(&path, detection, cancel)?;
        if detected.blank {
            return Err(QueryError::Unreadable {
                problem: FileProblem::EmptyText,
                source: "the file holds no text but whitespace".into(),
            });
        }
        if detected.in_place {
            let encoding = SourceEncoding {
                encoding: detected.encoding,
                lossy: false,
            };
            return Ok((Self::File(path), Some(encoding)));
        }
        let copy = decoding::convert(&path, detected.encoding, cancel)?;
        let encoding = SourceEncoding {
            encoding: detected.encoding,
            lossy: copy.lossy(),
        };
        let target = Self::Converted {
            original: path,
            copy: Arc::new(copy),
        };
        Ok((target, Some(encoding)))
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
    /// Delimited text only: how every scan reads the file, fixed when it was inspected.
    /// `None` for Parquet and JSON Lines.
    pub(super) csv: Option<CsvLayout>,
    /// JSON Lines only: how every scan infers types and how large a record it accepts,
    /// fixed when the file was inspected. `None` for other formats.
    pub(super) json: Option<JsonLayout>,
    /// Delimited-text columns forced to VARCHAR after a value did not fit the inferred
    /// type; kept across reloads while the names still exist.
    text_columns: Arc<[String]>,
    /// How much of a delimited file encoding detection reads when this source is
    /// inspected again: `Sample` as when opening, or `Whole` once a whole-file
    /// redetection was needed, so reloads and text fallbacks do not fall back to a
    /// sample that misses the file's real encoding. Ignored for Parquet.
    detection: Detection,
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
                projection(visible(self.columns.as_deref(), self.csv.as_ref())),
                reader(
                    &self.target,
                    self.info.format,
                    self.typing(),
                    self.ragged(),
                    self.lines()
                )
            ),
            tie_break: sql::TieBreak::FilePosition,
        }
    }

    /// How scans obtain column types: the fixed inspected types for delimited text, the
    /// inspected sample scope for JSON Lines. Parquet ignores the value.
    pub(super) fn typing(&self) -> Typing {
        match (&self.csv, self.json) {
            (Some(_), _) => Typing::Fixed,
            (None, Some(json)) => Typing::Sniff { whole: json.whole },
            (None, None) => Typing::Sniff { whole: false },
        }
    }

    /// How scans treat rows with a field count other than the header's
    /// (see `CsvLayout::ragged`); `Strict` for Parquet.
    fn ragged(&self) -> Ragged {
        self.csv.as_ref().map_or(Ragged::Strict, |csv| csv.ragged)
    }

    /// Longest line (CSV/TSV) or record (JSON Lines) scans accept (see
    /// `CsvLayout::lines` and `JsonLayout::lines`); `Default` for Parquet.
    fn lines(&self) -> Lines {
        match (&self.csv, self.json) {
            (Some(csv), _) => csv.lines,
            (None, Some(json)) => json.lines,
            (None, None) => Lines::Default,
        }
    }

    /// How inspecting this source again reads it: with its current text columns,
    /// encoding detection scope, handling of short and long rows, line limit and JSON
    /// type inference scope.
    fn rereading(&self) -> Reading {
        Reading {
            text: self.text_columns.clone(),
            detection: self.detection,
            ragged: self.ragged(),
            lines: self.lines(),
            whole_types: self.json.is_some_and(|json| json.whole),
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

impl DuckDbBackend {
    /// Create an empty registry whose database, opened on the first engine operation,
    /// applies `limits`. Performs no I/O.
    pub fn new(limits: EngineLimits) -> Self {
        Self {
            files: Mutex::new(Vec::new()),
            gate: Arc::new(Gate::default()),
            database: Arc::new(Database::new(limits)),
        }
    }
}

impl Default for DuckDbBackend {
    /// Create an empty registry with the fallback engine budgets of `EngineLimits`.
    fn default() -> Self {
        Self::new(EngineLimits::default())
    }
}

/// How inspection reads a text file; Parquet ignores it.
struct Reading {
    /// Columns to read as VARCHAR instead of their inferred type; names missing from
    /// the file are dropped.
    text: Arc<[String]>,
    /// How much of the file its encoding is detected from.
    detection: Detection,
    /// The least lenient handling of short and long rows to use, even if the sniffed
    /// rows do not need it (see `infer_types`, which may choose a more lenient one).
    ragged: Ragged,
    /// The lowest line limit to use, raised by `infer_types` (or, for JSON Lines,
    /// `read_schema`) when the sniffed rows need it.
    lines: Lines,
    /// JSON Lines only: infer column types from every line even when the file is too
    /// large to do so by default (see `sniffs_whole`).
    whole_types: bool,
}

impl Reading {
    /// How a newly opened file is read: no text columns, encoding detected from a
    /// sample (or every byte of small files), short and long rows and long lines
    /// handled only if the sniffed rows need it, and JSON types inferred from a sample
    /// (or every line of small files).
    fn opening() -> Self {
        Self {
            text: Arc::from([]),
            detection: Detection::Sample,
            ragged: Ragged::Strict,
            lines: Lines::Default,
            whole_types: false,
        }
    }
}

impl DuckDbBackend {
    /// Registered text source `source` (CSV, TSV or JSON Lines; only CSV or TSV when
    /// `delimited`) for `operation`.
    ///
    /// Unknown or closed IDs report `SourceUnavailable`; other formats report
    /// `operation` as unsupported.
    fn text_source(
        &self,
        source: usize,
        operation: Operation,
        delimited: bool,
    ) -> Result<FileSource, QueryError> {
        let file = self
            .registry()?
            .get(source)
            .and_then(Clone::clone)
            .ok_or_else(|| QueryError::from(RequestError::SourceUnavailable))?;
        let format = file.info.format;
        if !format.is_text() || (delimited && !format.is_delimited()) {
            return Err(RequestError::Unsupported(operation).into());
        }
        Ok(file)
    }

    /// Inspect a stable file or dataset folder under the engine gate and atomically
    /// register or replace it.
    ///
    /// Folders are enumerated and schema-checked before registration, and enumerated
    /// again afterwards so parts added meanwhile report `SourceChanged`. Reload failures
    /// preserve the prior descriptor, including its latched change flag.
    ///
    /// `reading` says how delimited text is read (see `Reading`); text that is not
    /// UTF-8 is converted to a UTF-8 copy before the engine gate is taken (see
    /// `Target::decode`). Parquet ignores it.
    fn inspect(
        &self,
        path: &Path,
        cancel: Cancellation,
        replacing: Option<usize>,
        columns: Option<Arc<[String]>>,
        reading: Reading,
    ) -> Result<Source, QueryError> {
        let Reading {
            text,
            detection,
            ragged,
            lines,
            whole_types,
        } = reading;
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
        // Stamped before decoding, so a change made while converting is detected below.
        let stamp = target.stamp()?;
        let (target, encoding) = target.decode(format, detection, &cancel)?;
        let _guard = lock_engine(&self.gate, Work::Short, &cancel)?;
        let session = self.database.connect()?;
        let conn = &session.conn;
        let _interrupt = stream::Interrupt::new(conn, cancel.clone())?;
        let Inspected {
            schema,
            csv,
            json,
            text,
        } = read_schema(conn, &target, format, &text, ragged, lines, whole_types)?;
        let file_position = orders_by_file_position(format, &schema);
        let (rows, parquet) = match format {
            SourceFormat::Parquet => {
                let (rows, summary) = parquet::summary(conn, schema.fields().len())?;
                (Some(rows), Some(summary))
            }
            SourceFormat::Csv | SourceFormat::Tsv | SourceFormat::JsonLines => (None, None),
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
            text_columns: text.to_vec(),
            encoding,
            null_padding: csv.as_ref().is_some_and(|csv| csv.ragged != Ragged::Strict),
            truncated_rows: csv
                .as_ref()
                .is_some_and(|csv| csv.ragged == Ragged::Truncate),
            long_lines: csv.as_ref().is_some_and(|csv| csv.lines == Lines::Long)
                || json.is_some_and(|json| json.lines == Lines::Long),
            whole_types: json.is_some_and(|json| json.whole),
        };
        let file = Some(FileSource {
            info: info.clone(),
            path,
            target,
            columns,
            csv,
            json,
            text_columns: text,
            detection,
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

/// Bind positional DuckDB type names as the connection-local `source_types` list,
/// passed as one NUL-joined parameter like `bind_paths`. The names come from DuckDB's
/// own inference (or are `VARCHAR`), never from file contents or user input.
fn bind_types(conn: &Connection, types: &[String]) -> Result<(), QueryError> {
    conn.execute(
        "SET VARIABLE source_types = string_split(?, chr(0))",
        [types.join("\0")],
    )?;
    Ok(())
}

/// Expose a file or dataset as the connection-local `current_file` view.
///
/// Binds the UTF-8 paths (and, for delimited text, the fixed types of `csv`) through
/// DuckDB variables rather than SQL interpolation, then defines the view over `reader`
/// with the `projection` of `columns` (or, when `csv` truncates long rows, of its header
/// columns; see `visible`). Without `csv`, delimited text infers types from a sample and
/// rejects short and long rows. JSON Lines infers types as `json` says (from a sample
/// without it). Returns errors for non-UTF-8 paths or reader/view setup.
pub(super) fn register(
    conn: &Connection,
    target: &Target,
    format: SourceFormat,
    csv: Option<&CsvLayout>,
    json: Option<JsonLayout>,
    columns: Option<&[String]>,
) -> Result<(), QueryError> {
    bind_paths(conn, target.files())?;
    let (typing, ragged, lines) = match (csv, json) {
        (Some(csv), _) => {
            bind_types(conn, &csv.types)?;
            (Typing::Fixed, csv.ragged, csv.lines)
        }
        (None, Some(json)) => (
            Typing::Sniff { whole: json.whole },
            Ragged::Strict,
            json.lines,
        ),
        (None, None) => (
            Typing::Sniff { whole: false },
            Ragged::Strict,
            Lines::Default,
        ),
    };
    Ok(conn.execute_batch(&format!(
        "CREATE TEMP VIEW current_file AS SELECT {} FROM {}",
        projection(visible(columns, csv)),
        reader(target, format, typing, ragged, lines)
    ))?)
}

/// Top-level names a scan selects: the chosen `columns`, or else, when `csv` truncates
/// long rows, its header columns, which leaves out the columns sniffed for fields past
/// the header. `None` selects every column.
fn visible<'a>(columns: Option<&'a [String]>, csv: Option<&'a CsvLayout>) -> Option<&'a [String]> {
    columns.or_else(|| csv.and_then(|csv| csv.header.as_deref()))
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

/// Plain delimited files up to this size are sniffed in full when opened, so their
/// inferred types fit every row; larger files infer from the first `SAMPLE_ROWS` rows.
/// A full sniff reads roughly 100 MiB per second.
const FULL_SNIFF_BYTES: u64 = 16 * 1024 * 1024;

/// Full-sniff limit for gzip or zstd files, which expand several times when read.
const FULL_SNIFF_COMPRESSED_BYTES: u64 = 4 * 1024 * 1024;

/// Rows sampled to infer the types of larger delimited files, and to detect the dialect
/// on every scan.
const SAMPLE_ROWS: u32 = 20_480;

/// Faulty rows one text-fallback pass records. This bounds memory, not accuracy: a
/// failing column hidden by the limit (or by an earlier error on the same row) is found
/// by the next pass.
const REJECTS_PER_PASS: u32 = 10_000;

/// Longest delimited-text line (record) `Lines::Long` scans accept, in bytes: 1 GiB
/// instead of DuckDB's default of 2,000,000, so files with very large fields
/// (documents, JSON, base64) open. The cap keeps a malformed file, such as one whose
/// unclosed quote turns the rest of the file into one field, failing with
/// `FileProblem::CsvLongLine` instead of buffering the whole file.
const MAX_LINE_BYTES: u64 = 1 << 30;

/// Read buffer of `Lines::Long` scans, in bytes. DuckDB requires buffers larger than the
/// line limit and otherwise sizes them at 16 times it, which would allocate 16 GiB
/// buffers for compressed files; just above the limit keeps memory at several times
/// the longest line.
const LONG_LINE_BUFFER_BYTES: u64 = MAX_LINE_BYTES + (1 << 20);

/// Longest delimited-text line (record) scans accept.
///
/// DuckDB sizes its read buffers from the line limit, and a file is split into buffers
/// for parallel scans, so a raised limit costs every scan of the file: larger buffers,
/// fewer threads, and whole-buffer allocations for compressed files. Only files with
/// such lines use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Lines {
    /// DuckDB's default limit (2,000,000 bytes) and buffers. Longer lines fail scans
    /// with `FileProblem::CsvLongLine`.
    Default,
    /// Lines up to `MAX_LINE_BYTES`, in buffers of `LONG_LINE_BUFFER_BYTES`.
    Long,
}

/// How a delimited-text reader obtains its column types. Parquet ignores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Typing {
    /// Infer types from the first `SAMPLE_ROWS` rows or, when `whole`, from every row.
    Sniff {
        /// Read the whole file to infer types instead of a sample.
        whole: bool,
    },
    /// Use the positional DuckDB type names bound as `source_types`.
    Fixed,
    /// Like `Fixed`, but skip rows whose values do not convert and record up to
    /// `REJECTS_PER_PASS` of them in the connection's `reject_errors` table.
    Rejects,
}

/// Table function reading the bound `source_paths` list.
///
/// Parquet uses `read_parquet`, with Hive partition columns only for partitioned
/// datasets. JSON Lines uses `read_json` with one value per line, inferring types from
/// the first `SAMPLE_ROWS` lines (every line for `Typing::Sniff { whole: true }`) and
/// accepting records up to `MAX_LINE_BYTES` with `Lines::Long`; it decompresses like
/// CSV and ignores `ragged`. CSV detects its dialect and TSV forces a tab delimiter; both decompress
/// `.gz` / `.zst` by file name, take their types as `typing` says, treat rows of
/// another width as `ragged` says and accept lines as long as `lines` allows. Padded
/// scans run on one thread, because DuckDB's parallel reader rejects padding as soon
/// as it meets a quoted field containing a newline. Parquet ignores `ragged` and
/// `lines`.
fn reader(
    target: &Target,
    format: SourceFormat,
    typing: Typing,
    ragged: Ragged,
    lines: Lines,
) -> String {
    let delimiter = match format {
        SourceFormat::Parquet => {
            let hive = target
                .parts()
                .is_some_and(|parts| !parts.partitions.is_empty());
            return format!(
                "read_parquet(getvariable('source_paths'), hive_partitioning = {hive})"
            );
        }
        SourceFormat::JsonLines => {
            let sample = match typing {
                Typing::Sniff { whole: true } => "-1".to_owned(),
                _ => SAMPLE_ROWS.to_string(),
            };
            let records = match lines {
                Lines::Default => String::new(),
                Lines::Long => format!(", maximum_object_size = {MAX_LINE_BYTES}"),
            };
            return format!(
                "read_json(getvariable('source_paths'), format = 'newline_delimited', \
                 sample_size = {sample}{records})"
            );
        }
        SourceFormat::Csv => "",
        SourceFormat::Tsv => ", delim = '\\t'",
    };
    let typing = match typing {
        Typing::Sniff { whole: true } => "sample_size = -1".to_owned(),
        Typing::Sniff { whole: false } => format!("sample_size = {SAMPLE_ROWS}"),
        Typing::Fixed => {
            format!("sample_size = {SAMPLE_ROWS}, types = getvariable('source_types')")
        }
        Typing::Rejects => format!(
            "sample_size = {SAMPLE_ROWS}, types = getvariable('source_types'), \
             store_rejects = true, rejects_limit = {REJECTS_PER_PASS}"
        ),
    };
    let ragged = match ragged {
        Ragged::Strict => "",
        Ragged::Pad => ", null_padding = true, parallel = false",
        Ragged::Truncate => ", null_padding = true, parallel = false, strict_mode = false",
    };
    format!(
        "read_csv(getvariable('source_paths'){delimiter}, {typing}{ragged}{})",
        line_options(lines)
    )
}

/// `read_csv` options, each with a leading comma, for the line limit `lines`; empty
/// for DuckDB's defaults.
fn line_options(lines: Lines) -> String {
    match lines {
        Lines::Default => String::new(),
        Lines::Long => {
            format!(", max_line_size = {MAX_LINE_BYTES}, buffer_size = {LONG_LINE_BUFFER_BYTES}")
        }
    }
}

/// Whether a delimited file is small enough to infer its types from every row.
/// Unreadable metadata falls back to sampling; the reader reports the real problem.
fn sniffs_whole(path: &Path) -> bool {
    let limit = if SourceFormat::is_compressed(path) {
        FULL_SNIFF_COMPRESSED_BYTES
    } else {
        FULL_SNIFF_BYTES
    };
    std::fs::metadata(path).is_ok_and(|metadata| metadata.len() <= limit)
}

/// How scans treat delimited-text rows whose field count differs from the header's.
/// Ordered from strictest to most lenient.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Ragged {
    /// Every row has the sniffed column count. Shorter rows fail scans with
    /// `FileProblem::CsvMissingColumns`, longer ones with `FileProblem::CsvColumns`.
    Strict,
    /// Rows with fewer fields than the header get NULL in the missing trailing columns,
    /// read on one thread (see `reader`). Longer rows still fail.
    Pad,
    /// Like `Pad`, and fields past the header are dropped: DuckDB's lenient mode cuts
    /// rows longer than the sniffed columns, and the view selects only the header
    /// columns (see `CsvLayout::header`) when the sniff added columns for them.
    Truncate,
}

/// How every scan of a delimited file reads it, decided once by `infer_types`.
#[derive(Clone, Debug)]
pub(super) struct CsvLayout {
    /// DuckDB type names of every sniffed column in file order, bound as
    /// `source_types`; with `Ragged::Truncate` this includes columns sniffed for fields
    /// past the header.
    pub(super) types: Arc<[String]>,
    /// How rows of another width than the header are read.
    pub(super) ragged: Ragged,
    /// `Ragged::Truncate` only: the header's columns, which scans select. `None`
    /// otherwise.
    pub(super) header: Option<Arc<[String]>>,
    /// Longest line scans accept.
    pub(super) lines: Lines,
}

/// How every scan of a JSON Lines file reads it, decided once by `read_schema`.
///
/// DuckDB infers the types again on every scan; the inference is deterministic for an
/// unchanged file, and changed files are rejected before scanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct JsonLayout {
    /// Infer column types from every line rather than the first `SAMPLE_ROWS`: always
    /// for files small enough (see `sniffs_whole`), and after a value further in did
    /// not fit the sampled types (see `Backend::text_fallback`). Whole-file inference
    /// reads the file once more on every scan.
    pub(super) whole: bool,
    /// Largest record scans accept: DuckDB's default, or `MAX_LINE_BYTES` once a larger
    /// record was found.
    pub(super) lines: Lines,
}

/// Column layout fixed for a delimited file by `infer_types`.
struct FixedTypes {
    /// Types and row handling every later scan uses.
    layout: CsvLayout,
    /// Requested text columns found in the file, in file order; their types are VARCHAR.
    text: Arc<[String]>,
}

/// Infer a delimited file's column types once, for every later scan to reuse.
///
/// Small files are sniffed in full (see `sniffs_whole`). If a full sniff cannot settle
/// on a dialect, as when one late row has extra fields, the sample is sniffed instead,
/// so the file still opens and only scans reaching that row report it.
///
/// Rows whose field count differs from the header's make DuckDB fall back to a single
/// column holding whole lines when they are in the sniffed rows. With `ragged` above
/// `Strict`, the file is sniffed with NULL padding, which instead reads such rows with
/// trailing columns padded, or added for extra fields. With `Strict`, the file is
/// sniffed both ways and the padded result is kept when its header columns (see
/// `header_width`) outnumber the columns of the plain sniff (or when only the padded
/// sniff succeeds). A genuine single-column file whose values contain commas therefore
/// stays one column. A sniff with columns past the header's fields (counted by
/// `header_fields`, so an empty trailing header field is not one) switches to
/// `Ragged::Truncate`, which keeps only the header columns; otherwise a padded sniff
/// pads. Irregular rows after the sniffed rows are left to the
/// `pad_rows` and `truncate_rows` repairs.
///
/// Sniffs use the `lines` limit; when a sniffed line is longer than the default limit,
/// the whole inference runs again with `Lines::Long`.
///
/// Returns DuckDB type names for every sniffed column in order, with columns named in
/// `text` replaced by `VARCHAR`, plus those names in file order (names absent from the
/// file are dropped).
fn infer_types(
    conn: &Connection,
    target: &Target,
    format: SourceFormat,
    text: &[String],
    ragged: Ragged,
    lines: Lines,
) -> Result<FixedTypes, QueryError> {
    match infer_layout(conn, target, format, text, ragged, lines) {
        Err(error) if lines == Lines::Default && line_too_long(&error) => {
            infer_layout(conn, target, format, text, ragged, Lines::Long)
        }
        result => result,
    }
}

/// Whether `error` is DuckDB's report of a line longer than the reader's limit.
fn line_too_long(error: &QueryError) -> bool {
    error.to_string().contains("Maximum line size")
}

/// One attempt of `infer_types` with the line limit `lines`.
fn infer_layout(
    conn: &Connection,
    target: &Target,
    format: SourceFormat,
    text: &[String],
    ragged: Ragged,
    lines: Lines,
) -> Result<FixedTypes, QueryError> {
    let describe = |whole: bool, ragged: Ragged| -> Result<Vec<(String, String)>, duckdb::Error> {
        conn.prepare(&format!(
            "SELECT column_name, column_type FROM (DESCRIBE SELECT * FROM {})",
            reader(target, format, Typing::Sniff { whole }, ragged, lines)
        ))?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
    };
    let whole = target.files().iter().all(|file| sniffs_whole(file));
    let sniff = |ragged: Ragged| {
        if whole {
            match describe(true, ragged) {
                Err(error) if error.to_string().contains("Error when sniffing file") => {
                    describe(false, ragged)
                }
                columns => columns,
            }
        } else {
            describe(false, ragged)
        }
    };
    bind_paths(conn, target.files())?;
    let (columns, ragged) = if ragged > Ragged::Strict {
        (sniff(Ragged::Pad)?, ragged)
    } else {
        let plain = sniff(Ragged::Strict);
        let better = |padded: &[(String, String)]| {
            let header = header_width(padded);
            plain
                .as_ref()
                .map_or(header > 0, |plain| header > plain.len())
        };
        match sniff(Ragged::Pad) {
            Ok(padded) if better(&padded) => (padded, Ragged::Pad),
            _ => (plain?, Ragged::Strict),
        }
    };
    let mut width = header_width(&columns);
    if width > 0 && width < columns.len() {
        // An empty trailing header field (a delimiter ending the header line) gets a
        // generated name too; only columns past the header's real fields are extra.
        // Unreadable header fields keep the name-based width.
        if let Ok(fields) = header_fields(conn, format, lines) {
            width = width.max(fields);
        }
    }
    let ragged = if width < columns.len() && width > 0 {
        Ragged::Truncate
    } else {
        ragged
    };
    let header = (ragged == Ragged::Truncate).then(|| {
        let width = if width == 0 { columns.len() } else { width };
        columns[..width]
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Arc<[String]>>()
    });
    let mut types = Vec::with_capacity(columns.len());
    let mut applied = Vec::new();
    for (name, inferred) in columns {
        if text.contains(&name) {
            types.push("VARCHAR".to_owned());
            applied.push(name);
        } else {
            types.push(inferred);
        }
    }
    Ok(FixedTypes {
        layout: CsvLayout {
            types: types.into(),
            ragged,
            header,
            lines,
        },
        text: applied.into(),
    })
}

/// Number of sniffed columns named by the header: all but the trailing ones DuckDB
/// named itself. DuckDB names columns the header lacks `column` plus their zero-padded
/// index (`column1`, `column02`); a padded sniff adds such columns at the end for rows
/// longer than the header. Zero when every name is generated (no header).
fn header_width(columns: &[(String, String)]) -> usize {
    let digits = columns.len().saturating_sub(1).to_string().len();
    let generated = columns
        .iter()
        .enumerate()
        .rev()
        .take_while(|(index, (name, _))| *name == format!("column{index:0digits$}"))
        .count();
    columns.len() - generated
}

/// Number of fields on the first line of the bound `source_paths`, empty ones included.
///
/// Reads that line as data with every field as text, padding with NULL, and with a
/// NULL marker no field can equal, so an empty field stays an empty string and only
/// padding is NULL; UNPIVOT then counts the non-NULL fields. Distinguishes an empty
/// trailing header field, which DuckDB names like a generated column, from columns a
/// padded sniff added for longer rows. Requires `bind_paths` first.
fn header_fields(
    conn: &Connection,
    format: SourceFormat,
    lines: Lines,
) -> Result<usize, duckdb::Error> {
    let delimiter = match format {
        SourceFormat::Tsv => ", delim = '\\t'",
        SourceFormat::Csv | SourceFormat::Parquet | SourceFormat::JsonLines => "",
    };
    let count: i64 = conn.query_row(
        &format!(
            "SELECT count(*) FROM (UNPIVOT (SELECT * FROM read_csv(getvariable('source_paths')\
             {delimiter}, header = false, all_varchar = true, null_padding = true, \
             parallel = false, sample_size = {SAMPLE_ROWS}, nullstr = 'rowglide:no-null'{}) \
             LIMIT 1) ON COLUMNS(*) INTO NAME name VALUE value)",
            line_options(lines)
        ),
        [],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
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

/// What inspection learned about a source's columns.
struct Inspected {
    /// Arrow schema of the full (unprojected) source.
    schema: arrow_schema::SchemaRef,
    /// Fixed delimited-text layout for every later scan; `None` for other formats.
    csv: Option<CsvLayout>,
    /// JSON Lines layout for every later scan; `None` for other formats.
    json: Option<JsonLayout>,
    /// Delimited-text columns read as VARCHAR on request, in file order.
    text: Arc<[String]>,
}

/// Register `target` as `current_file` and read its schema without fetching rows.
///
/// Delimited text first fixes its column types with `infer_types`, reading `text`
/// columns as VARCHAR and handling short and long rows at least as leniently as
/// `ragged` and accepting lines at least as long as `lines` allows. JSON Lines infers
/// its types from every line when `whole_types` is set or the file is small (see
/// `sniffs_whole`), and retries with `Lines::Long` when a sampled record is larger
/// than the default limit. Datasets with several parts must first pass `check_schemas`.
/// Recognized engine failures (not Parquet, encrypted, corrupt footer, non-UTF-8 or
/// undetectable CSV, permission denied) become `QueryError::Unreadable` with the engine
/// error kept as `source`, wrapped with the failing part for datasets; other failures,
/// including cancellation, pass through unchanged.
fn read_schema(
    conn: &Connection,
    target: &Target,
    format: SourceFormat,
    text: &[String],
    ragged: Ragged,
    lines: Lines,
    whole_types: bool,
) -> Result<Inspected, QueryError> {
    let read = |lines: Lines| -> Result<Inspected, QueryError> {
        let (csv, text) = if format.is_delimited() {
            let FixedTypes { layout, text } =
                infer_types(conn, target, format, text, ragged, lines)?;
            (Some(layout), text)
        } else {
            (None, Arc::from([]))
        };
        let json = (format == SourceFormat::JsonLines).then(|| JsonLayout {
            whole: whole_types || target.files().iter().all(|file| sniffs_whole(file)),
            lines,
        });
        register(conn, target, format, csv.as_ref(), json, None)?;
        if let Some(parts) = target.parts().filter(|parts| parts.files.len() > 1) {
            check_schemas(conn, parts)?;
        }
        let mut statement = conn.prepare("SELECT * FROM current_file LIMIT 0")?;
        Ok(Inspected {
            schema: statement.stream_arrow([])?.get_schema(),
            csv,
            json,
            text,
        })
    };
    let result = match read(lines) {
        Err(error)
            if format == SourceFormat::JsonLines
                && lines == Lines::Default
                && record_too_large(&error) =>
        {
            read(Lines::Long)
        }
        result => result,
    };
    result.map_err(|error| classify(error, target, format, Stage::Inspect))
}

/// Whether `error` is DuckDB's report of a JSON record larger than
/// `maximum_object_size`.
fn record_too_large(error: &QueryError) -> bool {
    error.to_string().contains("maximum_object_size")
}

/// Find every registered column whose values do not all convert to the fixed types.
///
/// Each pass scans the whole file under the engine gate with `Typing::Rejects` and
/// collects the columns of recorded conversion failures; those become VARCHAR for the
/// next pass, until a pass finds no new column. Every pass adds a column, so the number
/// of passes is bounded by the column count. Rows with structural problems are skipped
/// here and still fail normal scans. Returns names in discovery order; errors are
/// classified as scan failures.
fn failing_columns(
    conn: &Connection,
    file: &FileSource,
    cancel: &Cancellation,
) -> Result<Vec<String>, QueryError> {
    let Some(csv) = &file.csv else {
        return Ok(Vec::new());
    };
    let format = file.info.format;
    let scan = || -> Result<Vec<String>, QueryError> {
        bind_paths(conn, file.target.files())?;
        let mut types = csv.types.to_vec();
        bind_types(conn, &types)?;
        let names = {
            let mut statement = conn.prepare(&format!(
                "SELECT column_name FROM (DESCRIBE SELECT * FROM {})",
                reader(&file.target, format, Typing::Fixed, csv.ragged, csv.lines)
            ))?;
            statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        let pass = format!(
            "SELECT count(COLUMNS(*)) FROM (SELECT {} FROM {})",
            projection(visible(file.columns.as_deref(), Some(csv))),
            reader(&file.target, format, Typing::Rejects, csv.ragged, csv.lines)
        );
        let mut found = Vec::new();
        loop {
            cancel.check()?;
            bind_types(conn, &types)?;
            conn.prepare(&pass)?.query([])?.next()?;
            let failed = conn
                .prepare(
                    "SELECT DISTINCT column_name FROM reject_errors \
                     WHERE error_type = 'CAST' AND column_name IS NOT NULL",
                )?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            // The pass created these temporary tables; empty them for the next one.
            conn.execute_batch("DELETE FROM reject_errors; DELETE FROM reject_scans;")?;
            let mut progressed = false;
            for name in failed {
                if let Some(index) = names.iter().position(|column| *column == name)
                    && types[index] != "VARCHAR"
                {
                    types[index] = "VARCHAR".to_owned();
                    found.push(name);
                    progressed = true;
                }
            }
            if !progressed {
                return Ok(found);
            }
        }
    };
    scan().map_err(|error| classify(error, &file.target, format, Stage::Scan))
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
    if format.is_delimited()
        && !message.contains("not utf-8 encoded")
        && let Some(line) = csv_line(first)
    {
        return Some(if message.contains("Expected Number of Columns") {
            if fewer_columns(message) {
                FileProblem::CsvMissingColumns { line }
            } else {
                FileProblem::CsvColumns { line }
            }
        } else if first.starts_with("Conversion Error:") {
            FileProblem::CsvValue { line }
        } else if message.contains("Maximum line size") {
            FileProblem::CsvLongLine { line }
        } else {
            FileProblem::CsvRow { line }
        });
    }
    if format == SourceFormat::JsonLines {
        return json_problem(message);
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
        SourceFormat::Csv | SourceFormat::Tsv if message.contains("not utf-8 encoded") => {
            Some(FileProblem::NotUtf8)
        }
        SourceFormat::Csv | SourceFormat::Tsv if first.contains("Error when sniffing file") => {
            Some(FileProblem::CsvLayout)
        }
        _ => None,
    }
}

/// Classify a DuckDB JSON reader diagnostic: a record over `maximum_object_size`,
/// invalid UTF-8, malformed JSON on a line, or a value that does not fit the inferred
/// type on a line. Other text returns `None`.
fn json_problem(message: &str) -> Option<FileProblem> {
    if message.contains("maximum_object_size") {
        return Some(FileProblem::JsonLongLine);
    }
    if message.contains("invalid UTF-8 encoding") {
        return Some(FileProblem::NotUtf8);
    }
    let line = json_line(message)?;
    if message.contains("Malformed JSON") {
        Some(FileProblem::JsonSyntax { line })
    } else {
        Some(FileProblem::JsonValue { line })
    }
}

/// Extract the 1-based line number from a DuckDB JSON diagnostic's "line N" or
/// "record N".
fn json_line(message: &str) -> Option<u64> {
    ["in line ", "in record "].iter().find_map(|label| {
        let (_, rest) = message.split_once(label)?;
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        rest[..end].parse().ok()
    })
}

/// Whether a CSV column-count diagnostic reports fewer fields than expected, from its
/// "Expected Number of Columns: N Found: M" line. Unparseable counts return false.
fn fewer_columns(message: &str) -> bool {
    let count = |label: &str| -> Option<u64> {
        let (_, rest) = message.split_once(label)?;
        let rest = rest.trim_start();
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        rest[..end].parse().ok()
    };
    matches!(
        (count("Expected Number of Columns:"), count("Found:")),
        (Some(expected), Some(found)) if found < expected
    )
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
        self.inspect(path, cancel, None, None, Reading::opening())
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
        let (target, _) = target.decode(format, Detection::Sample, cancel)?;
        let _guard = lock_engine(&self.gate, Work::Short, cancel)?;
        let session = self.database.connect()?;
        let conn = &session.conn;
        let _interrupt = stream::Interrupt::new(conn, cancel.clone())?;
        let schema = read_schema(
            conn,
            &target,
            format,
            &[],
            Ragged::Strict,
            Lines::Default,
            false,
        )?
        .schema;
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
            .map(|file| (file.info.id, file.rereading()));
        let (id, reading) = existing.map_or((None, Reading::opening()), |(id, reading)| {
            (Some(id), reading)
        });
        self.inspect(&canonical, cancel, id, Some(columns.into()), reading)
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
        let reading = file.rereading();
        self.inspect(&file.path, cancel, Some(source), file.columns, reading)
    }

    /// Scan a CSV/TSV source for columns whose values do not fit the inferred types and,
    /// if any are found, reinspect it with those columns read as text. A JSON Lines
    /// source is instead reinspected with types inferred from every line (unless they
    /// already are, which returns the current descriptor unchanged).
    ///
    /// The scan holds one engine slot and reads the whole file at least once (see
    /// `failing_columns`); the reinspection then commits like `reload`, keeping the ID
    /// and bumping the schema revision, with earlier text columns kept. When no column
    /// fails, the registration is untouched and its current descriptor is returned.
    /// Parquet sources report `Operation::TextFallback` as unsupported; changed files
    /// report `SourceChanged`.
    fn text_fallback(&self, source: usize, cancel: Cancellation) -> Result<Source, QueryError> {
        let file = self.text_source(source, Operation::TextFallback, false)?;
        if let Some(json) = file.json {
            // JSON Lines has no per-column override: infer the types from every line,
            // which widens each column to fit all of its values.
            if json.whole {
                return Ok(file.info);
            }
            let reading = Reading {
                whole_types: true,
                ..file.rereading()
            };
            return self.inspect(&file.path, cancel, Some(source), file.columns, reading);
        }
        let found = {
            let _guard = lock_engine(&self.gate, Work::Short, &cancel)?;
            file.ensure_current()?;
            let session = self.database.connect()?;
            let conn = &session.conn;
            let _interrupt = stream::Interrupt::new(conn, cancel.clone())?;
            let found = failing_columns(conn, &file, &cancel)?;
            file.ensure_current()?;
            found
        };
        if found.is_empty() {
            return Ok(file.info);
        }
        let text = file.text_columns.iter().cloned().chain(found).collect();
        let reading = Reading {
            text,
            ..file.rereading()
        };
        self.inspect(&file.path, cancel, Some(source), file.columns, reading)
    }

    /// Detect a CSV/TSV source's encoding again from every byte and reinspect it,
    /// committing like `reload` (same ID, schema revision bumped, text columns kept
    /// while their names exist). Later reinspections keep whole-file detection.
    /// Conversion to UTF-8, when needed, runs before the engine gate is taken. Parquet
    /// sources report `Operation::DetectEncoding` as unsupported.
    fn redetect_encoding(&self, source: usize, cancel: Cancellation) -> Result<Source, QueryError> {
        let file = self.text_source(source, Operation::DetectEncoding, false)?;
        let reading = Reading {
            detection: Detection::Whole,
            ..file.rereading()
        };
        self.inspect(&file.path, cancel, Some(source), file.columns, reading)
    }

    /// Reinspect a CSV/TSV source with rows longer than the header cut to the header's
    /// columns (and short rows padded with NULL), committing like `reload` (same ID,
    /// schema revision bumped, text columns and encoding detection kept). Types are
    /// inferred again from a padded sniff; later reinspections keep truncating, and
    /// scans run on one thread (see `reader`). Parquet sources report
    /// `Operation::TruncateRows` as unsupported.
    fn truncate_rows(&self, source: usize, cancel: Cancellation) -> Result<Source, QueryError> {
        let file = self.text_source(source, Operation::TruncateRows, true)?;
        let reading = Reading {
            ragged: Ragged::Truncate,
            ..file.rereading()
        };
        self.inspect(&file.path, cancel, Some(source), file.columns, reading)
    }

    /// Reinspect a CSV/TSV source with short rows padded with NULL, committing like
    /// `reload` (same ID, schema revision bumped, text columns and encoding detection
    /// kept). Types are inferred again from a padded sniff; later reinspections keep
    /// padding, and scans run on one thread (see `reader`). Parquet sources report
    /// `Operation::PadRows` as unsupported.
    fn pad_rows(&self, source: usize, cancel: Cancellation) -> Result<Source, QueryError> {
        let file = self.text_source(source, Operation::PadRows, true)?;
        let current = file.rereading();
        let reading = Reading {
            ragged: current.ragged.max(Ragged::Pad),
            ..current
        };
        self.inspect(&file.path, cancel, Some(source), file.columns, reading)
    }

    /// Reinspect a CSV/TSV source with lines up to `MAX_LINE_BYTES` accepted, committing
    /// like `reload` (same ID, schema revision bumped, text columns, encoding detection
    /// and handling of short and long rows kept). Types are inferred again; later
    /// reinspections keep the raised limit, and scans use larger buffers (see `Lines`).
    /// Parquet sources report `Operation::ReadLongLines` as unsupported.
    fn read_long_lines(&self, source: usize, cancel: Cancellation) -> Result<Source, QueryError> {
        let file = self.text_source(source, Operation::ReadLongLines, false)?;
        let reading = Reading {
            lines: Lines::Long,
            ..file.rereading()
        };
        self.inspect(&file.path, cancel, Some(source), file.columns, reading)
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
                Operation::Metadata,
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
    use super::{Stage, csv_line, file_problem, header_width};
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
                "Invalid Input Error: CSV Error on Line: 30002\nOriginal Line: 30000,short\nExpected Number of Columns: 3 Found: 2\nPossible fixes:"
            ),
            Some(FileProblem::CsvMissingColumns { line: 30_002 })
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
                "Invalid Input Error: CSV Error on Line: 30002\nOriginal Line: 30000,yyy\nMaximum line size of 2000000 bytes exceeded. Actual Size:2500008 bytes."
            ),
            Some(FileProblem::CsvLongLine { line: 30_002 })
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

    /// DuckDB JSON reader diagnostics map to JSON Lines problems with their line; a
    /// data value mentioning UTF-8 is not mistaken for an encoding problem, and SQL
    /// mistakes stay raw.
    #[test]
    fn json_diagnostics_map_to_problems() {
        let json = |message| file_problem(message, SourceFormat::JsonLines, Stage::Scan);
        assert_eq!(
            json(
                "Invalid Input Error: Malformed JSON in file \"/d/a.jsonl\", at byte 8 in line 3: unexpected character. "
            ),
            Some(FileProblem::JsonSyntax { line: 3 })
        );
        assert_eq!(
            json(
                "Invalid Input Error: JSON transform error in file \"/d/a.jsonl\", in line 30001: Failed to cast value to numerical: \"utf8\"\nTry increasing 'sample_size', reducing 'maximum_depth'"
            ),
            Some(FileProblem::JsonValue { line: 30_001 })
        );
        assert_eq!(
            json(
                "Invalid Input Error: Malformed JSON in file \"/d/a.jsonl\", at byte 16 in line 30002: invalid UTF-8 encoding in string. "
            ),
            Some(FileProblem::NotUtf8)
        );
        assert_eq!(
            json(
                "Invalid Input Error: \"maximum_object_size\" of 16777216 bytes exceeded while reading file \"/d/a.jsonl\""
            ),
            Some(FileProblem::JsonLongLine)
        );
        assert_eq!(
            json("Binder Error: Referenced column \"x\" not found in FROM clause!"),
            None
        );
    }

    /// Only trailing names DuckDB generated (`column` plus the zero-padded index) are
    /// outside the header; a generated name between header names is an empty header
    /// field.
    #[test]
    fn header_width_ignores_trailing_generated_columns() {
        let columns = |names: &[&str]| {
            names
                .iter()
                .map(|name| ((*name).to_owned(), "VARCHAR".to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(header_width(&columns(&["a", "b", "c"])), 3);
        assert_eq!(header_width(&columns(&["a", "b", "c", "column3"])), 3);
        assert_eq!(header_width(&columns(&["text", "column1"])), 1);
        assert_eq!(header_width(&columns(&["a", "column1", "c"])), 3);
        assert_eq!(header_width(&columns(&["column0", "column1"])), 0);
        let mut wide = vec!["h0".to_owned(), "h1".to_owned()];
        wide.extend((2..12).map(|index| format!("column{index:02}")));
        let wide = wide.iter().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(header_width(&columns(&wide)), 2);
        // `column3` at index 3 of four columns is not zero-padded.
        assert_eq!(header_width(&columns(&["a", "b", "c", "column03"])), 4);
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
