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
    /// Delimited text read with bounded automatic type inference; no footer metadata.
    Csv,
}

impl SourceFormat {
    /// Detect a supported format from a case-insensitive `.parquet`, `.pq` or `.csv`
    /// extension. Returns `None` for other or missing extensions; contents are not read.
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("parquet") || extension.eq_ignore_ascii_case("pq") {
            Some(Self::Parquet)
        } else if extension.eq_ignore_ascii_case("csv") {
            Some(Self::Csv)
        } else {
            None
        }
    }

    /// Short, untranslated product name of this format for status and detail views.
    pub fn label(self) -> &'static str {
        match self {
            Self::Parquet => "Parquet",
            Self::Csv => "CSV",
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
    /// AND-connected typed predicates applied before sorting and paging.
    pub filters: Vec<crate::FilterCondition>,
    /// Expected source schema revision; a mismatch rejects the request as stale.
    pub schema_revision: u64,
    /// Optional global sort; `None` retains source order.
    pub sort: Option<Sort>,
    /// Row limit applied after filtering and sorting; `None` is unlimited.
    pub limit: Option<usize>,
    /// Rows skipped after filtering and sorting, before retaining the page.
    pub offset: usize,
}

/// User-authored SQL executed against one source exposed as `current_file`.
///
/// The text is executed with its own semantics: Browse ranges, filters and sorts never
/// apply. Mock backends accept only their documented presets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlQuery {
    /// Registered source ID bound to the `current_file` view.
    pub source: usize,
    /// One SELECT or WITH statement, validated by the backend before execution.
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

    /// Extensions map case-insensitively to one reader; other and missing ones are rejected.
    #[test]
    fn source_format_follows_extension() {
        for (path, expected) in [
            ("a.parquet", Some(SourceFormat::Parquet)),
            ("a.PQ", Some(SourceFormat::Parquet)),
            ("dir/b.Csv", Some(SourceFormat::Csv)),
            ("c.json", None),
            ("parquet", None),
        ] {
            assert_eq!(SourceFormat::from_path(Path::new(path)), expected, "{path}");
        }
        assert_eq!(SourceFormat::Csv.to_string(), "CSV");
    }
}
