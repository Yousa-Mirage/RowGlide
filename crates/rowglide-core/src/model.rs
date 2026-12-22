//! Source metadata, query descriptions and retained Arrow results.

use arrow_array::RecordBatch;
use arrow_schema::SchemaRef;
use std::{
    fmt,
    path::{Path, PathBuf},
};

/// Local file reader selected for a registered source.
///
/// The format is decided once, from the path extension, when a file is opened. All
/// reader-specific behavior dispatches on this type instead of comparing labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceFormat {
    /// Apache Parquet: typed columns, footer row count and logical schema metadata.
    Parquet,
    /// Comma-separated text (dialect detected), optionally gzip or zstd compressed.
    /// Column types are inferred when the file is opened; no footer metadata.
    Csv,
    /// Tab-separated text, optionally gzip or zstd compressed; otherwise read like CSV.
    Tsv,
    /// JSON Lines (newline-delimited JSON, `.jsonl` / `.ndjson`), optionally gzip or
    /// zstd compressed: one JSON value per line. Column types, including nested STRUCT
    /// and LIST, are inferred when the file is opened; no footer metadata.
    JsonLines,
}

impl SourceFormat {
    /// Detect a supported format from a case-insensitive file name: `.parquet` / `.pq`,
    /// or `.csv` / `.tsv` / `.jsonl` / `.ndjson` optionally followed by `.gz` or `.zst`.
    /// Returns `None` for other or missing extensions, including compressed Parquet and
    /// plain `.json`; contents are not read.
    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        if name.ends_with(".parquet") || name.ends_with(".pq") {
            return Some(Self::Parquet);
        }
        let name = name
            .strip_suffix(".gz")
            .or_else(|| name.strip_suffix(".zst"))
            .unwrap_or(&name);
        if name.ends_with(".csv") {
            Some(Self::Csv)
        } else if name.ends_with(".tsv") {
            Some(Self::Tsv)
        } else if name.ends_with(".jsonl") || name.ends_with(".ndjson") {
            Some(Self::JsonLines)
        } else {
            None
        }
    }

    /// Whether the file name ends in `.gz` or `.zst` (case-insensitive), which the
    /// text readers decompress transparently. Parquet is never compressed
    /// as a whole file.
    pub fn is_compressed(path: &Path) -> bool {
        path.file_name()
            .and_then(|name| name.to_str())
            .map(str::to_ascii_lowercase)
            .is_some_and(|name| name.ends_with(".gz") || name.ends_with(".zst"))
    }

    /// Whether the source is delimited text (CSV or TSV) read with inferred column types.
    pub fn is_delimited(self) -> bool {
        matches!(self, Self::Csv | Self::Tsv)
    }

    /// Whether the source is a text file (CSV, TSV or JSON Lines) whose encoding is
    /// detected, and converted to UTF-8 when needed, before it is read.
    pub fn is_text(self) -> bool {
        matches!(self, Self::Csv | Self::Tsv | Self::JsonLines)
    }

    /// Short, untranslated product name of this format for status and detail views.
    pub fn label(self) -> &'static str {
        match self {
            Self::Parquet => "Parquet",
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::JsonLines => "JSON Lines",
        }
    }
}

impl fmt::Display for SourceFormat {
    /// Write the same label returned by `SourceFormat::label`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Metadata for a dataset registered with one backend instance.
///
/// The identifier is backend-local, not a persistent file ID. This record contains
/// no Arrow buffers or open file handles; an unknown row count stays `None`.
#[derive(Clone, Debug)]
pub struct Source {
    /// Backend-local handle used by `BrowseQuery::source` and `SqlQuery::source`.
    pub id: usize,
    /// Registered source schema, independent of SQL projections and retained results.
    pub schema: SchemaRef,
    /// Incremented on successful reload; zero identifies the initial registration.
    pub schema_revision: u64,
    /// Human-readable file, folder or fixture name displayed in Folder Tabs.
    pub name: String,
    /// Canonical local file or dataset folder; `None` for in-memory fixtures.
    pub path: Option<PathBuf>,
    /// Reader used for this source; fixtures declare the format they imitate.
    pub format: SourceFormat,
    /// Exact source row count when known without a count scan; otherwise unknown.
    pub rows: Option<usize>,
    /// Footer summary for real Parquet sources; absent for CSV and simulated files.
    /// For datasets it aggregates every part.
    pub parquet: Option<crate::ParquetSummary>,
    /// Part count and Hive keys when the source is a folder dataset; `None` for files.
    pub dataset: Option<crate::DatasetSummary>,
    /// Delimited-text columns read as text because some value did not fit the type
    /// inferred when the file was opened, in schema order. Empty for every other source
    /// and for CSV/TSV files whose inferred types fit all rows.
    pub text_columns: Vec<String>,
    /// Character encoding delimited text is decoded from; `None` for Parquet and
    /// simulated sources.
    pub encoding: Option<SourceEncoding>,
    /// Delimited text only: rows with fewer fields than the header are read with NULL
    /// in the missing trailing columns, and scans read the file on one thread. Set at
    /// inspection when the sampled rows need it, or by `Backend::pad_rows`; `false` for
    /// Parquet, simulated sources and files whose sampled rows are all complete.
    pub null_padding: bool,
    /// Delimited text only: how many trailing columns, past the header's, hold the
    /// extra fields of rows longer than the header (as text, NULL in shorter rows);
    /// nonzero implies `null_padding`. Set at inspection from the sniffed rows, or by
    /// `Backend::widen_rows` from the widest row of the whole file; 0 for Parquet,
    /// simulated sources and files whose rows are no longer than the header.
    pub extra_columns: usize,
    /// Delimited text only: `Backend::widen_rows` scanned the whole file for its widest
    /// row before this inspection, so every row fits the columns. Reloads clear it,
    /// since the file may have changed; `false` for other sources.
    pub widest_row_scanned: bool,
    /// Delimited text only: scans accept lines (records) up to 1 GiB instead of the
    /// engine's default limit of about 2 MB, with buffers sized to match, which makes
    /// scans of large files slower and less parallel. Set at inspection when the sniffed
    /// rows need it, or by `Backend::read_long_lines`; `false` for Parquet, simulated
    /// sources and files whose lines fit the default limit.
    pub long_lines: bool,
    /// JSON Lines only: column types are inferred from every line instead of a sample,
    /// because the file is small or after `Backend::text_fallback`; `false` otherwise.
    pub whole_types: bool,
}

/// A character encoding delimited text can be decoded from.
///
/// Wraps an encoding of the WHATWG Encoding Standard. Names are that standard's
/// canonical names, such as `UTF-8`, `GBK` or `Shift_JIS`; they are product names and
/// are not translated.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TextEncoding(&'static encoding_rs::Encoding);

impl TextEncoding {
    /// UTF-8, the encoding DuckDB reads natively.
    pub const UTF_8: Self = Self(&encoding_rs::UTF_8_INIT);

    /// Wrap an `encoding_rs` encoding for core-internal decoding.
    pub(crate) fn new(encoding: &'static encoding_rs::Encoding) -> Self {
        Self(encoding)
    }

    /// Canonical WHATWG name, e.g. `GBK` or `windows-1252`.
    pub fn name(self) -> &'static str {
        self.0.name()
    }

    /// Resolve a WHATWG label such as `gbk`, `latin1` or `utf-8`, ignoring case and
    /// surrounding whitespace. Labels the standard maps to its `replacement` encoding
    /// (for example ISO-2022-KR) resolve to `None`, since they cannot be decoded.
    pub fn for_label(label: &str) -> Option<Self> {
        encoding_rs::Encoding::for_label_no_replacement(label.as_bytes()).map(Self)
    }

    /// Whether this is UTF-8, which is read without conversion.
    pub fn is_utf8(self) -> bool {
        self.0 == encoding_rs::UTF_8
    }

    /// The wrapped `encoding_rs` encoding.
    pub(crate) fn encoding(self) -> &'static encoding_rs::Encoding {
        self.0
    }
}

impl fmt::Debug for TextEncoding {
    /// Write the canonical name, like `Display`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

impl fmt::Display for TextEncoding {
    /// Write the canonical name returned by `TextEncoding::name`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// The encoding a delimited source is read in, and how faithful the decoding was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceEncoding {
    /// Encoding detected for the file's bytes, which they are decoded from.
    pub encoding: TextEncoding,
    /// Some byte sequences were invalid in `encoding` and are shown as U+FFFD. Valid
    /// UTF-8 is read in place and never lossy; UTF-8 with a few invalid bytes is
    /// converted like any other encoding and is.
    pub lossy: bool,
}

/// A single-column ordering applied to the complete filtered Browse result.
///
/// The column index refers to the source schema. Backends keep nulls last in both
/// directions and use source order to resolve ties before selecting a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    /// Zero-based index into the registered source schema.
    pub column: usize,
    /// Descending when true, ascending when false; nulls remain last.
    pub descending: bool,
}

/// Structured Browse request: typed filters, one optional sort and an explicit range.
///
/// Every field describes the complete source; backends filter and sort all rows before
/// applying `offset` and `limit`. `Default` selects source zero with no row limit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowseQuery {
    /// Registered source ID within the backend handling this request.
    pub source: usize,
    /// Case-insensitive substring searched across supported text columns.
    pub search: String,
    /// AND-connected groups of alternative typed predicates, applied before sorting and
    /// paging.
    pub filters: Vec<crate::FilterGroup>,
    /// Expected source schema revision; a mismatch rejects the request as stale.
    pub schema_revision: u64,
    /// Optional global sort; `None` retains source order.
    pub sort: Option<Sort>,
    /// Row limit applied after filtering and sorting; `None` is unlimited.
    pub limit: Option<usize>,
    /// Rows skipped after filtering and sorting, before retaining the page.
    pub offset: usize,
}

impl BrowseQuery {
    /// Every filter condition in editor order, regardless of its group.
    pub fn conditions(&self) -> impl Iterator<Item = &crate::FilterCondition> {
        self.filters.iter().flat_map(crate::FilterGroup::conditions)
    }
}

/// User-authored SQL executed against one source exposed as `current_file`.
///
/// The text is executed with its own semantics: Browse ranges, filters and sorts never
/// apply. Mock backends accept only their documented presets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlQuery {
    /// Registered source ID bound to the `current_file` view.
    pub source: usize,
    /// One read-only query statement (SELECT, WITH, FROM-first, PIVOT, SUMMARIZE, DESCRIBE, …), validated by the backend before execution.
    pub text: String,
}

/// Engine-independent request for one registered source.
///
/// Browse and SQL requests carry disjoint parameters, so a request can never combine
/// SQL text with Browse ranges or filters.
#[derive(Clone, Debug, PartialEq)]
pub enum Query {
    /// Structured filtering, sorting and paging over the registered source.
    Browse(BrowseQuery),
    /// Explicit SQL statement with its own result schema and ordering.
    Sql(SqlQuery),
}

impl Query {
    /// Build an SQL request for `source` with the given statement text.
    pub fn sql(source: usize, text: impl Into<String>) -> Self {
        Self::Sql(SqlQuery {
            source,
            text: text.into(),
        })
    }

    /// Registered source ID targeted by either request kind.
    pub fn source(&self) -> usize {
        match self {
            Self::Browse(query) => query.source,
            Self::Sql(query) => query.source,
        }
    }
}

impl Default for Query {
    /// An unfiltered, unlimited Browse request for source zero.
    fn default() -> Self {
        Self::Browse(BrowseQuery::default())
    }
}

impl From<BrowseQuery> for Query {
    /// Wrap a structured Browse request.
    fn from(query: BrowseQuery) -> Self {
        Self::Browse(query)
    }
}

impl From<SqlQuery> for Query {
    /// Wrap an explicit SQL request.
    fn from(query: SqlQuery) -> Self {
        Self::Sql(query)
    }
}

/// File format of an exported result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// Comma-separated text with a header row; nested values are written as text.
    Csv,
    /// Zstandard-compressed Parquet that keeps the result's column types.
    Parquet,
    /// One JSON object per line; nested values stay JSON arrays and objects.
    JsonLines,
}

impl ExportFormat {
    /// Every format, in the order menus offer them.
    pub const ALL: [Self; 3] = [Self::Csv, Self::Parquet, Self::JsonLines];

    /// Conventional file name extension, without the leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Parquet => "parquet",
            Self::JsonLines => "jsonl",
        }
    }
}

/// Typed Arrow buffers retained for display, independent of source metadata.
///
/// This container represents either a complete Browse page from `BrowsePage::load`
/// or an explicit bounded preview from `Self::collect`. Its row count describes
/// only retained rows; it is not the total number of matching source rows.
pub struct Preview {
    /// Query-result schema, available even when no rows were retained.
    pub schema: SchemaRef,
    /// Typed result batches in display order; their buffers remain shared by Arrow.
    pub batches: Vec<RecordBatch>,
    /// Number of retained rows across `batches`.
    pub rows: usize,
    /// Optional exact cursor-result total; Browse page collection leaves it unknown.
    pub total_rows: Option<usize>,
    /// Whether legacy collection stopped at a budget boundary after fetching a batch.
    /// Complete Browse pages leave this false and expose `PageResult::has_next` instead.
    pub truncated: bool,
}

impl Preview {
    /// Collect a test preview of at most 8,192 rows and 16 MiB of batch buffers.
    ///
    /// This blocking helper exists only with the `test-support` feature. Production SQL
    /// uses `crate::QueryResult`; Browse pagination uses `crate::BrowsePage`.
    /// It sets `truncated` when collection stops at a budget boundary, preserves
    /// the cursor's optional total, and drops the cursor on every return path.
    ///
    /// # Errors
    ///
    /// Propagates cancellation and batch-reading errors. Budget exhaustion produces a
    /// successful, explicitly truncated preview rather than a complete result.
    #[cfg(any(test, feature = "test-support"))]
    pub fn collect(
        mut cursor: Box<dyn crate::BatchCursor>,
        cancellation: &crate::Cancellation,
    ) -> Result<Self, crate::QueryError> {
        const MAX_ROWS: usize = 8192;
        const MAX_BYTES: usize = 16 * 1024 * 1024;

        let mut preview = Self {
            schema: cursor.schema(),
            total_rows: cursor.total_rows(),
            batches: vec![],
            rows: 0,
            truncated: false,
        };
        let mut bytes = 0;

        loop {
            cancellation.check()?;
            let Some(batch) = cursor.next_batch()? else {
                break;
            };

            // Bound retained rows and memory even when the source is larger.
            let remaining = MAX_ROWS - preview.rows;
            if remaining == 0 || bytes + batch.get_array_memory_size() > MAX_BYTES {
                preview.truncated = true;
                break;
            }

            let keep = remaining.min(batch.num_rows());
            bytes += batch.get_array_memory_size();
            preview.rows += keep;
            preview.batches.push(batch.slice(0, keep));
            if keep < batch.num_rows() {
                preview.truncated = true;
                break;
            }
        }

        Ok(preview)
    }

    /// Locate a zero-based retained-result row and its offset inside an Arrow batch.
    ///
    /// Returns `None` for an out-of-range index. The lookup walks batch lengths without
    /// copying data; the returned reference remains borrowed from this preview.
    pub fn row(&self, mut row: usize) -> Option<(&RecordBatch, usize)> {
        for batch in &self.batches {
            if row < batch.num_rows() {
                return Some((batch, row));
            }
            row -= batch.num_rows();
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::SourceFormat;
    use std::path::Path;

    /// Names map case-insensitively to one reader; compressed text formats are accepted,
    /// compressed Parquet and other or missing extensions are rejected.
    #[test]
    fn source_format_follows_extension() {
        for (path, expected) in [
            ("a.parquet", Some(SourceFormat::Parquet)),
            ("a.PQ", Some(SourceFormat::Parquet)),
            ("dir/b.Csv", Some(SourceFormat::Csv)),
            ("b.csv.GZ", Some(SourceFormat::Csv)),
            ("b.tsv", Some(SourceFormat::Tsv)),
            ("b.TSV.zst", Some(SourceFormat::Tsv)),
            ("d.jsonl", Some(SourceFormat::JsonLines)),
            ("d.NDJSON.gz", Some(SourceFormat::JsonLines)),
            ("d.jsonl.zst", Some(SourceFormat::JsonLines)),
            ("b.parquet.gz", None),
            ("b.gz", None),
            ("b.csv.bz2", None),
            ("c.json", None),
            ("parquet", None),
            ("csv", None),
        ] {
            assert_eq!(SourceFormat::from_path(Path::new(path)), expected, "{path}");
        }
        assert!(SourceFormat::is_compressed(Path::new("a.CSV.Gz")));
        assert!(!SourceFormat::is_compressed(Path::new("a.csv")));
        assert_eq!(SourceFormat::Csv.to_string(), "CSV");
        assert_eq!(SourceFormat::Tsv.to_string(), "TSV");
        assert_eq!(SourceFormat::JsonLines.to_string(), "JSON Lines");
        assert!(SourceFormat::JsonLines.is_text() && !SourceFormat::JsonLines.is_delimited());
    }
}
