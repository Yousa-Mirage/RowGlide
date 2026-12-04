//! SQL validation and parameterized browse queries.

use crate::{BrowseQuery, Query, QueryError};
use arrow_schema::Schema;
use duckdb::types::Value;
use sqlparser::{
    dialect::DuckDbDialect,
    parser::ParserError,
    tokenizer::{Token, Tokenizer},
};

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

/// Leading keywords of the statements SQL requests may run: queries (including DuckDB's
/// FROM-first form) and DuckDB's query-shaped statements, which only read.
const QUERY_KEYWORDS: &[&str] = &[
    "SELECT",
    "WITH",
    "FROM",
    "VALUES",
    "TABLE",
    "PIVOT",
    "UNPIVOT",
    "SUMMARIZE",
    "DESCRIBE",
    "SHOW",
];

/// Keywords that make a WITH statement change data when they appear outside parentheses.
const CHANGE_KEYWORDS: &[&str] = &["INSERT", "UPDATE", "DELETE", "MERGE"];

/// Check that user SQL is exactly one read-only query and return it unchanged.
///
/// The text is only tokenized, never parsed, so DuckDB-specific syntax (PIVOT,
/// SUMMARIZE, `**`, list comprehensions, POSITIONAL JOIN, …) reaches DuckDB as written
/// and DuckDB reports its syntax errors. Tokens split statements at semicolons outside
/// strings, quoted identifiers and comments: DuckDB would run every statement but the
/// last while preparing several, so exactly one non-empty statement is required. It
/// must start with `(` or one of `QUERY_KEYWORDS`, and a WITH statement must not use
/// `CHANGE_KEYWORDS` outside parentheses. No row limit is added; the statement keeps its
/// own LIMIT/OFFSET semantics.
///
/// Returns `QueryError::Sql` for text that cannot be tokenized (such as an unterminated
/// string) and `RequestError::NotSingleQuery` for other statement shapes. This
/// validator is not a sandbox for untrusted SQL; DuckDB remains the execution authority.
fn validate_sql(sql: &str) -> Result<String, QueryError> {
    let tokens = Tokenizer::new(&DuckDbDialect {}, sql)
        .tokenize()
        .map_err(ParserError::from)?;
    let mut statements = tokens
        .split(|token| *token == Token::SemiColon)
        .map(|statement| {
            statement
                .iter()
                .filter(|token| !matches!(token, Token::Whitespace(_)))
                .collect::<Vec<_>>()
        })
        .filter(|statement| !statement.is_empty());
    let (Some(statement), None) = (statements.next(), statements.next()) else {
        return Err(crate::RequestError::NotSingleQuery.into());
    };
    let query = match statement.first() {
        Some(Token::LParen) => true,
        Some(first) => keyword(first).is_some_and(|word| {
            QUERY_KEYWORDS.contains(&word.as_str())
                && (word != "WITH" || !changes_data(&statement))
        }),
        None => false,
    };
    if !query {
        return Err(crate::RequestError::NotSingleQuery.into());
    }
    Ok(sql.to_owned())
}

/// Upper-cased text of an unquoted word token; `None` for quoted identifiers and
/// other tokens.
fn keyword(token: &Token) -> Option<String> {
    match token {
        Token::Word(word) if word.quote_style.is_none() => Some(word.value.to_ascii_uppercase()),
        _ => None,
    }
}

/// Whether one of `CHANGE_KEYWORDS` appears outside parentheses in `statement`, as in
/// `WITH t AS (…) DELETE FROM …`. Words inside CTE bodies or subqueries do not count.
fn changes_data(statement: &[&Token]) -> bool {
    let mut depth = 0_usize;
    statement.iter().any(|token| {
        match token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && keyword(token).is_some_and(|word| CHANGE_KEYWORDS.contains(&word.as_str()))
    })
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

#[cfg(test)]
mod tests {
    use super::validate_sql;
    use crate::{QueryError, RequestError};

    /// DuckDB query syntax passes through unchanged, including trailing semicolons and
    /// comments, semicolons inside strings, and CTE bodies naming change keywords.
    #[test]
    fn duckdb_queries_pass_unchanged() -> Result<(), QueryError> {
        for sql in [
            "SELECT [x * 2 FOR x IN [1, 2]] AS l",
            "SELECT * FROM current_file USING SAMPLE 1",
            "SELECT #1 FROM current_file",
            "SELECT 2 ** 3 AS p",
            "SUMMARIZE current_file",
            "DESCRIBE current_file",
            "PIVOT current_file ON b USING sum(a)",
            "UNPIVOT current_file ON COLUMNS(*) INTO NAME n VALUE v",
            "SELECT * FROM range(3) t(x) POSITIONAL JOIN current_file",
            "FROM current_file SELECT a",
            "VALUES (1), (2)",
            "SHOW TABLES",
            "(SELECT 1) UNION ALL (SELECT 2)",
            "-- note\nselect 'a;b' AS s; -- done",
            "WITH t AS (SELECT 'delete' AS x, (SELECT 1) AS y) SELECT * FROM t;;",
            "SELECT $$it's; fine$$ AS s",
        ] {
            assert_eq!(validate_sql(sql)?, sql);
        }
        Ok(())
    }

    /// Several statements, statements that change data or settings, and empty text are
    /// rejected before DuckDB sees them; untokenizable text is an SQL error.
    #[test]
    fn other_statements_are_rejected() {
        for sql in [
            "",
            " ; -- nothing",
            "SELECT 1; SELECT 2",
            "SELECT 1; DROP TABLE current_file",
            "DELETE FROM current_file",
            "INSERT INTO t VALUES (1)",
            "WITH t AS (SELECT 1) DELETE FROM current_file",
            "WITH t AS (SELECT 1) INSERT INTO x SELECT * FROM t",
            "COPY current_file TO 'out.csv'",
            "CREATE TABLE t AS SELECT 1",
            "ATTACH 'other.db'",
            "SET threads = 1",
            "PRAGMA version",
            "CALL pragma_version()",
            "EXPLAIN ANALYZE SELECT 1",
            "\"SELECT\" * FROM current_file",
        ] {
            assert!(
                matches!(
                    validate_sql(sql),
                    Err(QueryError::Request(RequestError::NotSingleQuery))
                ),
                "{sql:?}"
            );
        }
        assert!(matches!(
            validate_sql("SELECT 'unterminated"),
            Err(QueryError::Sql(_))
        ));
    }
}
