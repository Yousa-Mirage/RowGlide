//! Engine-independent query failures with structured, locale-neutral causes.
//!
//! Every condition a user can act on has a typed variant so presentation layers can
//! translate it. Engine, file-format and SQL-parser failures keep their original error
//! as an opaque `source`, so this contract does not depend on a particular engine.

use std::{error::Error, path::PathBuf, sync::Arc};

/// Opaque, thread-safe underlying error retained as a failure's `source`.
pub type BoxedError = Box<dyn Error + Send + Sync + 'static>;

/// Optional backend capability that an implementation may not provide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    /// Registering a local file from a filesystem path.
    OpenFile,
    /// Reinspecting an already registered file after it changed.
    ReloadFile,
    /// Registering a file with only a chosen subset of its columns.
    SelectColumns,
    /// Reading the complete logical schema of a source.
    Metadata,
    /// Rereading delimited-text columns as text after a value did not fit their type.
    TextFallback,
    /// Detecting a delimited-text file's encoding again from every byte.
    DetectEncoding,
    /// Rereading a delimited-text file with short rows padded with NULL.
    PadRows,
    /// Rereading a delimited-text file with the fields of rows longer than the header
    /// kept in extra columns.
    WidenRows,
    /// Rereading a delimited-text file with lines longer than the default limit allowed.
    ReadLongLines,
    /// Writing a complete query result to a file.
    Export,
    /// Summarizing one column of a complete query result.
    ColumnStats,
}

/// Invalid or no-longer-applicable request that the caller can correct.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    /// The backend does not implement this optional operation for the source.
    #[error("Operation is unavailable: {0:?}")]
    Unsupported(Operation),
    /// The path does not name a regular file.
    #[error("Select a regular Parquet, CSV or TSV file")]
    NotAFile,
    /// The file name does not end in a supported Parquet, CSV or TSV extension.
    #[error(
        "Select a Parquet (.parquet, .pq), CSV (.csv) or TSV (.tsv) file; CSV and TSV may be .gz or .zst compressed"
    )]
    UnsupportedFormat,
    /// The engine requires a UTF-8 path and this path is not valid UTF-8.
    #[error("File path must be valid UTF-8")]
    NonUtf8Path,
    /// The source ID was closed or never registered with this backend.
    #[error("File is no longer available")]
    SourceUnavailable,
    /// A column selection was empty.
    #[error("Select at least one column")]
    NoColumnsSelected,
    /// A column selection named this column more than once or named a missing column.
    #[error("Invalid column selection: {0}")]
    InvalidColumn(String),
    /// SQL text was not exactly one read-only query statement (see the DuckDB validator).
    #[error("Enter exactly one read-only query")]
    NotSingleQuery,
    /// The requested sort column is not part of the source schema.
    #[error("Sort column is no longer available")]
    SortColumnMissing,
    /// Limit was not positive, or Limit/Offset do not fit the supported signed range.
    #[error("Limit must be positive; Offset and the page range must fit a signed 64-bit integer")]
    InvalidRange,
    /// `ROWGLIDE_CACHE_DIR` was set to an empty value.
    #[error("ROWGLIDE_CACHE_DIR cannot be empty")]
    EmptyCacheDirectory,
    /// No per-user cache directory could be located for temporary files.
    #[error("Cannot locate the user cache directory")]
    CacheDirectoryUnavailable,
    /// A cache or result budget was zero.
    #[error("Cache budgets must be positive")]
    NonPositiveBudget,
    /// The export destination is a file the source reads; replacing it would destroy
    /// the data being exported.
    #[error("Choose an export file other than the source file")]
    ExportOverwritesSource,
    /// The export destination is inside the dataset folder being exported; a new file
    /// there changes the dataset (a Parquet file even becomes one of its parts).
    #[error("Choose a folder outside the dataset folder for the export")]
    ExportIntoDataset,
    /// The requested result row has not been produced or lies outside the result.
    #[error("Result row is unavailable")]
    RowUnavailable,
}

/// A bounded resource budget would be exceeded; nothing is silently truncated.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum LimitError {
    /// Logical schema metadata is larger than the `bytes` budget.
    #[error("Schema metadata exceeds the {bytes}-byte memory budget")]
    Metadata {
        /// Maximum retained metadata bytes.
        bytes: usize,
    },
    /// One batch is larger than the whole memory cache budget.
    #[error("A batch exceeds the memory cache budget; select smaller values")]
    MemoryCache,
    /// Memory could not be reclaimed by evicting or spilling other results.
    #[error("Cannot reclaim SQL result memory; release results or narrow the query")]
    MemoryReclaim,
    /// The result has more than `batches` indexed segments.
    #[error("Result exceeds the {batches}-batch index budget; narrow the query or add LIMIT")]
    BatchIndex {
        /// Maximum indexed batches per result.
        batches: usize,
    },
    /// All SQL results together exceed the global temporary disk budget, which UTF-8
    /// copies of text files share.
    #[error("SQL results exceed the global disk cache budget; release results or narrow the query")]
    DiskCache,
    /// The UTF-8 copy of a text file in another encoding does not fit in what remains of
    /// the global temporary disk budget; the partial copy is removed.
    #[error(
        "The UTF-8 copy of the file exceeds the remaining disk cache budget; close SQL results or raise ROWGLIDE_DISK_LIMIT_GIB"
    )]
    TextCopyDisk,
    /// Too many cache reads are already waiting.
    #[error("Too many pending cache reads; retry later")]
    PendingReads,
    /// A delimited-text row has more than `fields` fields, too many to keep as columns;
    /// usually a wrong delimiter or a damaged file.
    #[error("A row has more than {fields} fields")]
    CsvFields {
        /// Most columns a delimited file may have.
        fields: usize,
    },
    /// A dataset folder holds more than `parts` Parquet files; nothing is truncated.
    #[error("Folder contains more than {parts} Parquet files")]
    DatasetParts {
        /// Maximum accepted part files per dataset.
        parts: usize,
    },
}

/// Why a folder cannot be opened as one Parquet dataset.
///
/// Every path is relative to the dataset folder, so messages stay short and do not
/// expose the user's directory layout above it.
#[derive(Debug, thiserror::Error)]
pub enum DatasetError {
    /// The folder (after skipping hidden and `_`-prefixed entries) has no Parquet file.
    #[error("Folder contains no Parquet files")]
    NoParquetFiles,
    /// The folder is a Delta Lake table; reading its part files directly would include
    /// logically deleted data.
    #[error("Delta Lake tables are not supported")]
    DeltaTable,
    /// The folder is an Apache Iceberg table; its data must be read through table metadata.
    #[error("Iceberg tables are not supported")]
    IcebergTable,
    /// A subfolder (or symlinked folder) is not a `key=value` Hive partition.
    #[error("Subfolder {0} is not a key=value partition")]
    UnsupportedDirectory(PathBuf),
    /// This part's partition keys differ from those of the first part.
    #[error("{0} does not use the same partition folders as the other parts")]
    InconsistentPartitions(PathBuf),
    /// This part's top-level columns, order or logical types differ from `reference`.
    #[error("{part} has a different schema than {reference}")]
    SchemaMismatch {
        /// First part, in sorted order, whose schema differs.
        part: PathBuf,
        /// First part of the dataset, whose schema all others must match.
        reference: PathBuf,
    },
    /// Reading one part or partition folder failed.
    #[error("{part}: {source}")]
    Part {
        /// Part file or folder that failed.
        part: PathBuf,
        /// Classified or raw failure for that part.
        #[source]
        source: Box<QueryError>,
    },
}

/// Recognized reason a file could not be read as the format its extension names.
///
/// Classified while opening, reloading or querying a file so presentation layers can
/// explain the cause without showing engine diagnostics. Unrecognized failures keep
/// their original `QueryError` variant instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileProblem {
    /// The path does not exist (anymore).
    NotFound,
    /// The operating system denied read access.
    PermissionDenied,
    /// A `.parquet` / `.pq` file is empty, truncated or not Parquet at all.
    NotParquet,
    /// The Parquet file is encrypted and no key is configured.
    Encrypted,
    /// The Parquet footer metadata could not be decoded.
    CorruptParquet,
    /// A Parquet data page could not be decompressed or decoded while reading rows,
    /// although the footer is valid.
    CorruptData,
    /// A CSV/TSV file read as UTF-8 contains bytes that are not valid UTF-8; it is in
    /// another encoding (for example GBK) that detection did not find.
    NotUtf8,
    /// A `.gz` / `.zst` CSV/TSV file's compressed data is damaged or truncated.
    CorruptCompression,
    /// The CSV delimiter, quoting or row structure could not be detected.
    CsvLayout,
    /// A CSV/TSV file holds no text, or only whitespace (after decompression and any
    /// byte-order mark), so it has neither a header nor rows.
    EmptyText,
    /// CSV row `line` (1-based, counting the header) has more fields than the detected
    /// columns, or a column count the reader did not report; found after the inference
    /// sample. Reinspecting with `Backend::widen_rows` keeps the extra fields in extra
    /// columns.
    CsvColumns {
        /// File line reported by the reader.
        line: u64,
    },
    /// CSV row `line` (1-based, counting the header) has fewer fields than the detected
    /// columns and short rows are not padded; found after the inference sample.
    /// Reinspecting with `Backend::pad_rows` reads it with NULL in the missing columns.
    CsvMissingColumns {
        /// File line reported by the reader.
        line: u64,
    },
    /// A value on CSV `line` cannot be converted to the column type inferred from the
    /// sampled rows.
    CsvValue {
        /// File line reported by the reader.
        line: u64,
    },
    /// CSV `line` is longer than the line limit scans use; found after the inference
    /// sample, or longer than even the raised limit. Reinspecting with
    /// `Backend::read_long_lines` raises the limit.
    CsvLongLine {
        /// File line reported by the reader.
        line: u64,
    },
    /// CSV `line` cannot be parsed for another reason, such as broken quoting.
    CsvRow {
        /// File line reported by the reader.
        line: u64,
    },
    /// JSON Lines parsing failed at `line` (1-based). The reader continues an unfinished
    /// value onto the next line, so the broken value may start on an earlier line.
    JsonSyntax {
        /// File line reported by the reader.
        line: u64,
    },
    /// A value on JSON Lines `line` does not fit the column type inferred from the
    /// sampled lines; found after the inference sample. Reinspecting with
    /// `Backend::text_fallback` infers the types from every line instead.
    JsonValue {
        /// File line reported by the reader.
        line: u64,
    },
    /// A JSON Lines record is larger than the reader's object size limit; the reader
    /// reports no line number for it. Reinspecting with `Backend::read_long_lines`
    /// raises the limit.
    JsonLongLine,
}

impl std::fmt::Display for FileProblem {
    /// Write a short, locale-neutral English description of the problem.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("File not found"),
            Self::PermissionDenied => f.write_str("Permission denied"),
            Self::NotParquet => f.write_str("Not a valid Parquet file, or the file is incomplete"),
            Self::Encrypted => f.write_str("Encrypted Parquet files are not supported"),
            Self::CorruptParquet => f.write_str("Parquet metadata is corrupt"),
            Self::CorruptData => f.write_str("Parquet data is damaged"),
            Self::NotUtf8 => f.write_str("CSV file is not UTF-8 encoded"),
            Self::CorruptCompression => f.write_str("Compressed data is damaged or truncated"),
            Self::CsvLayout => f.write_str("Cannot detect the CSV structure"),
            Self::EmptyText => f.write_str("CSV file is empty"),
            Self::CsvColumns { line } => {
                write!(f, "CSV line {line} has a different number of columns")
            }
            Self::CsvMissingColumns { line } => {
                write!(f, "CSV line {line} has fewer columns than the header")
            }
            Self::CsvValue { line } => write!(
                f,
                "CSV line {line} has a value that does not match its column type"
            ),
            Self::CsvLongLine { line } => write!(f, "CSV line {line} is too long"),
            Self::CsvRow { line } => write!(f, "CSV line {line} cannot be parsed"),
            Self::JsonSyntax { line } => write!(f, "Invalid JSON at JSON Lines line {line}"),
            Self::JsonValue { line } => write!(
                f,
                "JSON Lines line {line} has a value that does not match its column type"
            ),
            Self::JsonLongLine => f.write_str("A JSON Lines record is too large"),
        }
    }
}

/// Failure shared by backend operations, batch collection and the UI.
///
/// Cancellation is distinct from invalid requests, budgets and data/engine failures.
/// External failures keep their original cause through `Error::source`; only internal
/// invariant violations carry free-form text.
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    /// Typed Browse predicate validation failed before execution.
    #[error(transparent)]
    Filter(#[from] crate::FilterError),
    /// The request's cancellation token was observed by background work.
    #[error("Query cancelled")]
    Cancelled,
    /// The registered file changed or became inaccessible; explicitly reload before reading again.
    #[error("Source file changed or is unavailable; reload the file before querying")]
    SourceChanged,
    /// The request is invalid or no longer applies; the caller can correct it.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// A bounded memory, disk or queue budget would be exceeded.
    #[error(transparent)]
    Limit(#[from] LimitError),
    /// Arrow construction, conversion or IPC processing failed; retains its cause.
    #[error("Arrow data error: {0}")]
    Data(#[from] arrow_schema::ArrowError),
    /// File access, temporary-directory creation or worker-thread startup failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// A folder could not be opened as one Parquet dataset.
    #[error(transparent)]
    Dataset(#[from] DatasetError),
    /// Opening or reloading a file failed for a recognized reason.
    #[error("{problem}: {source}")]
    Unreadable {
        /// Classified cause shown to the user.
        problem: FileProblem,
        /// Original I/O or engine error with full diagnostics.
        #[source]
        source: BoxedError,
    },
    /// The query engine rejected configuration, preparation or execution.
    #[error("Query engine: {0}")]
    Engine(#[source] BoxedError),
    /// The file's format metadata could not be decoded or is unsupported.
    #[error("File format: {0}")]
    Format(#[source] BoxedError),
    /// User SQL could not be parsed before engine execution.
    #[error("Invalid SQL: {0}")]
    Sql(#[source] BoxedError),
    /// Temporary result storage failed; retains the I/O error and cache context.
    #[error("Result cache: {0}")]
    CacheIo(#[source] std::io::Error),
    /// Writing the temporary UTF-8 copy of a delimited file in another encoding failed,
    /// for example because the disk is full; retains the I/O error.
    #[error("Cannot write the UTF-8 copy of the file: {0}")]
    TextCopy(#[source] std::io::Error),
    /// Creating, replacing or naming the exported file failed, for example because the
    /// folder is not writable; retains the I/O error.
    #[error("Cannot write the export file: {0}")]
    Export(#[source] std::io::Error),
    /// Shared cache-read failure delivered to multiple waiters without losing its source.
    #[error("Cache read failed: {0}")]
    CacheRead(#[source] Arc<QueryError>),
    /// Internal invariant or worker-protocol violation; indicates a bug, not user input.
    #[error("Internal error: {0}")]
    Internal(String),
}

impl QueryError {
    /// Build an internal invariant failure from a static or formatted description.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }
}
