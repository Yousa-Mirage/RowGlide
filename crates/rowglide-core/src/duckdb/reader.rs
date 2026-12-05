//! Source registration and DuckDB reader construction.
//!
//! Builds the table-function calls that read registered files (`read_parquet`,
//! `read_csv`, `read_json`), binds their paths and fixed types through connection
//! variables instead of SQL text, defines the `current_file` view, and infers the
//! column layout of delimited files once so every later scan reuses it.

use super::{engine::Target, sql};
use crate::{QueryError, RequestError, SourceFormat};
use duckdb::Connection;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Bind `files` as the connection-local `source_paths` VARCHAR list.
///
/// The list travels as one parameter, never as SQL text: paths are joined with NUL,
/// which no platform allows in a path, and split again by the built-in `string_split`.
/// They are read as literal paths; unlike a glob, `[`, `*` and `?` have no meaning.
pub(super) fn bind_paths(conn: &Connection, files: &[PathBuf]) -> Result<(), QueryError> {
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
pub(super) fn bind_types(conn: &Connection, types: &[String]) -> Result<(), QueryError> {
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
pub(super) fn visible<'a>(
    columns: Option<&'a [String]>,
    csv: Option<&'a CsvLayout>,
) -> Option<&'a [String]> {
    columns.or_else(|| csv.and_then(|csv| csv.header.as_deref()))
}

/// Select list for the registered columns: `*`, or each chosen top-level name in the
/// given order, quoted as an identifier.
pub(super) fn projection(columns: Option<&[String]>) -> String {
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
pub(super) fn reader(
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
pub(super) fn sniffs_whole(path: &Path) -> bool {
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
pub(super) struct FixedTypes {
    /// Types and row handling every later scan uses.
    pub(super) layout: CsvLayout,
    /// Requested text columns found in the file, in file order; their types are VARCHAR.
    pub(super) text: Arc<[String]>,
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
pub(super) fn infer_types(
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

#[cfg(test)]
mod tests {
    use super::header_width;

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
}
