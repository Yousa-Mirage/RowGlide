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

/// Build SQL and ordered bind values for a Browse or explicit SQL request.
///
/// Browse requests go through `browse`; SQL text is validated by `validate_sql` and
/// executed without bind values. Returns the errors of whichever path applies.
pub(super) fn build(query: &Query, schema: &Schema) -> Result<(String, Vec<Value>), QueryError> {
    match query {
        Query::Browse(query) => browse(query, schema),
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

/// Build a parameterized Browse statement over `current_file`.
///
/// Filters text columns, applies a source-schema sort with source-order tie breaking,
/// then honors the requested Limit/Offset. Returns errors for invalid filters, missing
/// sort columns or ranges outside signed 64-bit integers.
pub(super) fn browse(
    query: &BrowseQuery,
    schema: &Schema,
) -> Result<(String, Vec<Value>), QueryError> {
    let mut sql = "SELECT * FROM current_file".to_string();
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
        sql.push_str(&format!(
            " ORDER BY {} {} NULLS LAST, row_number() OVER ()",
            identifier(field.name()),
            if sort.descending { "DESC" } else { "ASC" }
        ));
        // Preserve source order among equal values across independent pages.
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
