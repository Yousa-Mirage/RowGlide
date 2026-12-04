//! SQL validation and parameterized browse queries.

use crate::{BrowseQuery, Query, QueryError};
use arrow_schema::Schema;
use duckdb::types::Value;
use sqlparser::{ast::Statement, dialect::DuckDbDialect, parser::Parser};

/// Quote one SQL identifier, doubling embedded double quotes.
///
/// The result is suitable for a column name, not a literal value or a SQL fragment;
/// filter values continue to use bound parameters.
pub(super) fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// How equal sort keys keep source order across independently queried Browse pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TieBreak {
    /// Order by the Parquet reader's virtual `file_index` and `file_row_number`
    /// columns: the part's position in the bound file list and the row's position in
    /// that part. Stable by construction and lets DuckDB sort in parallel and use
    /// Top-N, but the columns exist only when reading Parquet directly (not through a
    /// view) and only when no real column has either name.
    FilePosition,
    /// Number rows in scan order with `row_number() OVER ()`. Works for any relation
    /// but numbers every row in one single-threaded window before sorting.
    ScanOrder,
}

/// Relation that Browse reads, paired with the tie-break it supports.
pub(super) struct BrowseSource {
    /// `SELECT … FROM …` producing exactly the registered columns; filters, ordering and
    /// paging are appended to it.
    pub(super) relation: String,
    /// Ordering among equal sort keys; must be valid for `relation`.
    pub(super) tie_break: TieBreak,
}

impl BrowseSource {
    /// Read the registered `current_file` view, which hides reader virtual columns.
    pub(super) fn view() -> Self {
        Self {
            relation: "SELECT * FROM current_file".into(),
            tie_break: TieBreak::ScanOrder,
        }
    }
}

/// Build SQL and ordered bind values for a Browse or explicit SQL request.
///
/// Browse requests go through `browse` over `source`; SQL text is validated by
/// `validate_sql` and executed without bind values against `current_file`. Returns
/// the errors of whichever path applies.
pub(super) fn build(
    query: &Query,
    schema: &Schema,
    source: &BrowseSource,
) -> Result<(String, Vec<Value>), QueryError> {
    match query {
        Query::Browse(query) => browse(query, schema, source),
        Query::Sql(query) => Ok((validate_sql(&query.text)?, vec![])),
    }
}

/// Parse user SQL as exactly one SELECT/WITH query and return its normalized text.
///
/// No row limit is added; the statement keeps its own LIMIT/OFFSET semantics. Returns
/// parser errors or an invalid-request error for other statement shapes. This
/// validator is not a sandbox for untrusted SQL; DuckDB remains the execution authority.
fn validate_sql(sql: &str) -> Result<String, QueryError> {
    let statements = Parser::parse_sql(&DuckDbDialect {}, sql)?;
    let [Statement::Query(select)] = statements.as_slice() else {
        return Err(QueryError::from(crate::RequestError::NotSingleQuery));
    };
    Ok(select.to_string())
}

/// Build a parameterized Browse statement over `source`.
///
/// Applies typed filters, a source-schema sort whose equal keys keep source order via
/// `source.tie_break`, then the requested Limit/Offset. Returns errors for invalid
/// filters, missing sort columns or ranges outside signed 64-bit integers.
pub(super) fn browse(
    query: &BrowseQuery,
    schema: &Schema,
    source: &BrowseSource,
) -> Result<(String, Vec<Value>), QueryError> {
    let mut sql = source.relation.clone();
    let (conditions, mut params) = super::filter::predicates(query, schema)?;
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    if let Some(sort) = query.sort {
        let field = schema
            .fields()
            .get(sort.column)
            .ok_or_else(|| QueryError::from(crate::RequestError::SortColumnMissing))?;
        // Preserve source order among equal values across independent pages.
        let tie_break = match source.tie_break {
            TieBreak::FilePosition => "file_index, file_row_number",
            TieBreak::ScanOrder => "row_number() OVER ()",
        };
        sql.push_str(&format!(
            " ORDER BY {} {} NULLS LAST, {tie_break}",
            identifier(field.name()),
            if sort.descending { "DESC" } else { "ASC" }
        ));
    }
    // Honor the requested range after filtering and global sorting.
    if let Some(limit) = query.limit {
        sql.push_str(" LIMIT ?");
        params
            .push(Value::BigInt(i64::try_from(limit).map_err(|_| {
                QueryError::from(crate::RequestError::InvalidRange)
            })?));
    }
    sql.push_str(" OFFSET ?");
    params
        .push(Value::BigInt(i64::try_from(query.offset).map_err(
            |_| QueryError::from(crate::RequestError::InvalidRange),
        )?));
    Ok((sql, params))
}
