//! SQL validation and parameterized browse queries.

use crate::{BrowseQuery, Query, QueryError};
use arrow_schema::Schema;
use duckdb::types::Value;
use sqlparser::{
    dialect::{Dialect, DuckDbDialect},
    parser::ParserError,
    tokenizer::{Location, Token, Tokenizer},
};
use std::any::TypeId;

/// sqlparser's DuckDB dialect for tokenizing, plus DuckDB's `E'…'` escape strings.
///
/// sqlparser's `DuckDbDialect` does not tokenize `E'…'`, so a backslash-escaped quote
/// such as `E'\''` would end the string early for the validator but not for DuckDB,
/// hiding semicolons and parentheses DuckDB executes, or rejecting valid text. This
/// wrapper reports itself as the DuckDB dialect and forwards every tokenizer hook
/// `DuckDbDialect` overrides; the other hooks keep sqlparser's defaults, as they do
/// for `DuckDbDialect` itself.
#[derive(Debug)]
struct DuckDbTokens;

impl Dialect for DuckDbTokens {
    /// Identify as `DuckDbDialect`, so DuckDB-only tokens such as `//` are recognized.
    fn dialect(&self) -> TypeId {
        TypeId::of::<DuckDbDialect>()
    }

    /// Whether `ch` can start an unquoted identifier in DuckDB.
    fn is_identifier_start(&self, ch: char) -> bool {
        DuckDbDialect {}.is_identifier_start(ch)
    }

    /// Whether `ch` can continue an unquoted identifier in DuckDB.
    fn is_identifier_part(&self, ch: char) -> bool {
        DuckDbDialect {}.is_identifier_part(ch)
    }

    /// Whether DuckDB's `~~` LIKE operators are tokens.
    fn supports_tilde_like_match_operator(&self) -> bool {
        DuckDbDialect {}.supports_tilde_like_match_operator()
    }

    /// Whether numeric literals may contain `_` separators.
    fn supports_numeric_literal_underscores(&self) -> bool {
        DuckDbDialect {}.supports_numeric_literal_underscores()
    }

    /// Whether block comments nest.
    fn supports_nested_comments(&self) -> bool {
        DuckDbDialect {}.supports_nested_comments()
    }

    /// DuckDB reads `E'…'` as a string with backslash escapes.
    fn supports_string_escape_constant(&self) -> bool {
        true
    }
}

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
    /// Select list producing exactly the registered columns: `*` or quoted names.
    pub(super) columns: String,
    /// What the select list reads: the `current_file` view or a reader call.
    pub(super) from: String,
    /// Ordering among equal sort keys; must be valid for `from`.
    pub(super) tie_break: TieBreak,
}

impl BrowseSource {
    /// Read the registered `current_file` view, which hides reader virtual columns.
    pub(super) fn view() -> Self {
        Self {
            columns: "*".into(),
            from: "current_file".into(),
            tie_break: TieBreak::ScanOrder,
        }
    }
}

/// Names of the tie-break columns a sorted Browse page appends after the registered
/// columns, so the page's first and last rows can become anchors; `TieBreak::ScanOrder`
/// uses only the first. Stripped before rows reach the caller. A source with a column of
/// either name (in any letter case) pages without them.
pub(super) const TIE_COLUMNS: [&str; 2] = ["__rowglide_tie_0", "__rowglide_tie_1"];

/// Position of one row in a sorted, filtered Browse view, from an earlier page.
///
/// Rows after it in the view's order are exactly those with a later sort key, or a NULL
/// key when the anchor's is not NULL (NULLs sort last), or an equal key and a later
/// tie-break. Valid only for the same source revision, search, filters and sort.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Anchor {
    /// The row's sort key, bound as a parameter whose type DuckDB takes from the sort
    /// column; `Value::Null` for a NULL key.
    pub(super) key: Value,
    /// The row's tie-break values: file index and row number for
    /// `TieBreak::FilePosition`, the scan-order row number for `TieBreak::ScanOrder`.
    pub(super) tie: Vec<i64>,
}

/// Start of a sorted Browse page relative to a known anchor, replacing a large OFFSET.
pub(super) struct Seek<'a> {
    /// A row at or before the page's first row in the view's order.
    pub(super) anchor: &'a Anchor,
    /// Whether the anchor row itself is read (it is the page's first row) rather than
    /// only the rows after it.
    pub(super) inclusive: bool,
    /// Rows from where reading starts to the page's first row, skipped with OFFSET.
    pub(super) skip: usize,
}

/// A statement to run with its bind values.
pub(super) struct Statement {
    /// SQL text containing only quoted identifiers and `?` placeholders for values.
    pub(super) sql: String,
    /// Values for the placeholders, in order.
    pub(super) params: Vec<Value>,
    /// Trailing tie-break columns (see `TIE_COLUMNS`) the result carries after the
    /// registered columns; 0 when none.
    pub(super) ties: usize,
}

/// Build SQL and ordered bind values for a Browse or explicit SQL request.
///
/// Browse requests go through `browse` over `source`, starting after `seek` when
/// given; SQL text is validated by `validate_sql` and executed without bind values
/// against `current_file`. Returns the errors of whichever path applies.
pub(super) fn build(
    query: &Query,
    schema: &Schema,
    source: &BrowseSource,
    seek: Option<Seek<'_>>,
) -> Result<Statement, QueryError> {
    match query {
        Query::Browse(query) => browse(query, schema, source, seek),
        Query::Sql(query) => Ok(Statement {
            sql: validate_sql(&query.text)?,
            params: vec![],
            ties: 0,
        }),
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
    let tokens = Tokenizer::new(&DuckDbTokens, sql)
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
            QUERY_KEYWORDS.contains(&word.as_str()) && (word != "WITH" || !changes_data(&statement))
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
/// `source.tie_break`, then the requested Limit/Offset. A sorted page also returns the
/// tie-break columns (see `TIE_COLUMNS`) unless the schema uses their names, and with
/// `seek` it reads only rows after the anchor (or from it, when inclusive) and skips
/// `seek.skip` of them instead of
/// `query.offset`, so DuckDB keeps a heap of one page rather than of every row before
/// it. A seek whose tie-break does not fit the source is ignored. Returns errors for
/// invalid filters, missing sort columns or ranges outside signed 64-bit integers.
pub(super) fn browse(
    query: &BrowseQuery,
    schema: &Schema,
    source: &BrowseSource,
    seek: Option<Seek<'_>>,
) -> Result<Statement, QueryError> {
    let (conditions, mut params) = super::filter::predicates(query, schema)?;
    let filtered = |sql: &mut String| {
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
    };
    let range = |value: usize| {
        i64::try_from(value)
            .map(Value::BigInt)
            .map_err(|_| QueryError::from(crate::RequestError::InvalidRange))
    };
    let Some(sort) = query.sort else {
        let mut sql = format!("SELECT {} FROM {}", source.columns, source.from);
        filtered(&mut sql);
        if let Some(limit) = query.limit {
            sql.push_str(" LIMIT ?");
            params.push(range(limit)?);
        }
        sql.push_str(" OFFSET ?");
        params.push(range(query.offset)?);
        return Ok(Statement {
            sql,
            params,
            ties: 0,
        });
    };
    let field = schema
        .fields()
        .get(sort.column)
        .ok_or_else(|| QueryError::from(crate::RequestError::SortColumnMissing))?;
    let key = identifier(field.name());
    let direction = if sort.descending { "DESC" } else { "ASC" };
    let ties = schema.fields().iter().all(|field| {
        TIE_COLUMNS
            .iter()
            .all(|name| !field.name().eq_ignore_ascii_case(name))
    });
    let tie_names = TIE_COLUMNS.map(identifier);
    let tie_count = match source.tie_break {
        TieBreak::FilePosition => 2,
        TieBreak::ScanOrder => 1,
    };
    let seek = seek.filter(|seek| ties && seek.anchor.tie.len() == tie_count);
    let mut sql = match (source.tie_break, ties) {
        (TieBreak::FilePosition, true) => format!(
            "SELECT {}, file_index AS {}, file_row_number AS {} FROM {}",
            source.columns, tie_names[0], tie_names[1], source.from
        ),
        (TieBreak::ScanOrder, true) => {
            let mut inner = format!(
                "SELECT {}, row_number() OVER () AS {} FROM {}",
                source.columns, tie_names[0], source.from
            );
            filtered(&mut inner);
            format!("SELECT * FROM ({inner})")
        }
        (_, false) => format!("SELECT {} FROM {}", source.columns, source.from),
    };
    let mut predicates = Vec::new();
    if source.tie_break == TieBreak::FilePosition || !ties {
        predicates.extend(conditions.iter().cloned());
    }
    if let Some(seek) = &seek {
        let from = if seek.inclusive { ">=" } else { ">" };
        let after_tie = match source.tie_break {
            TieBreak::FilePosition => {
                format!("(file_index > ? OR (file_index = ? AND file_row_number {from} ?))")
            }
            TieBreak::ScanOrder => format!("{} {from} ?", tie_names[0]),
        };
        let tie_params = match source.tie_break {
            TieBreak::FilePosition => vec![
                Value::BigInt(seek.anchor.tie[0]),
                Value::BigInt(seek.anchor.tie[0]),
                Value::BigInt(seek.anchor.tie[1]),
            ],
            TieBreak::ScanOrder => vec![Value::BigInt(seek.anchor.tie[0])],
        };
        if seek.anchor.key == Value::Null {
            predicates.push(format!("({key} IS NULL AND {after_tie})"));
        } else {
            let later = if sort.descending { "<" } else { ">" };
            predicates.push(format!(
                "({key} {later} ? OR {key} IS NULL OR ({key} = ? AND {after_tie}))"
            ));
            params.push(seek.anchor.key.clone());
            params.push(seek.anchor.key.clone());
        }
        params.extend(tie_params);
    }
    if !predicates.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&predicates.join(" AND "));
    }
    // Preserve source order among equal values across independent pages.
    let tie_break = match (source.tie_break, ties) {
        (TieBreak::FilePosition, _) => "file_index, file_row_number".to_owned(),
        (TieBreak::ScanOrder, true) => tie_names[0].clone(),
        (TieBreak::ScanOrder, false) => "row_number() OVER ()".to_owned(),
    };
    sql.push_str(&format!(
        " ORDER BY {key} {direction} NULLS LAST, {tie_break}"
    ));
    // Honor the requested range after filtering and global sorting.
    if let Some(limit) = query.limit {
        sql.push_str(" LIMIT ?");
        params.push(range(limit)?);
    }
    sql.push_str(" OFFSET ?");
    params.push(range(seek.as_ref().map_or(query.offset, |seek| seek.skip))?);
    Ok(Statement {
        sql,
        params,
        ties: if ties { tie_count } else { 0 },
    })
}

/// Build a statement producing the complete result of `query`, for writing to a file.
///
/// Browse requests keep their search, filters and sort but drop Limit and Offset (see
/// `browse_all`); SQL text is reduced to its single statement by `single_statement`
/// and placed on its own lines, so a trailing line comment cannot hide the caller's
/// closing parenthesis. The statement carries no tie-break columns.
pub(super) fn export(
    query: &Query,
    schema: &Schema,
    source: &BrowseSource,
) -> Result<Statement, QueryError> {
    match query {
        Query::Browse(query) => browse_all(query, schema, source),
        Query::Sql(query) => Ok(Statement {
            sql: format!("\n{}\n", single_statement(&query.text)?),
            params: vec![],
            ties: 0,
        }),
    }
}

/// Build the parameterized, unpaged Browse result over `source`.
///
/// Rows match the search and filters and follow the same order as Browse pages: the
/// sort key with nulls last, then source order (`file_index, file_row_number`, or
/// `row_number() OVER ()` in scan order), so the file lists rows exactly as paging
/// through the view would. The ordering columns are not selected. Returns errors for
/// invalid filters and missing sort columns.
fn browse_all(
    query: &BrowseQuery,
    schema: &Schema,
    source: &BrowseSource,
) -> Result<Statement, QueryError> {
    let (conditions, params) = super::filter::predicates(query, schema)?;
    let mut sql = format!("SELECT {} FROM {}", source.columns, source.from);
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    if let Some(sort) = query.sort {
        let field = schema
            .fields()
            .get(sort.column)
            .ok_or_else(|| QueryError::from(crate::RequestError::SortColumnMissing))?;
        let direction = if sort.descending { "DESC" } else { "ASC" };
        let tie_break = match source.tie_break {
            TieBreak::FilePosition => "file_index, file_row_number",
            TieBreak::ScanOrder => "row_number() OVER ()",
        };
        sql.push_str(&format!(
            " ORDER BY {} {direction} NULLS LAST, {tie_break}",
            identifier(field.name())
        ));
    }
    Ok(Statement {
        sql,
        params,
        ties: 0,
    })
}

/// Return the text of the one statement in valid user SQL, without the semicolons and
/// the whitespace or comments around it, so it can be nested in another statement.
///
/// Rejects text `validate_sql` rejects, and with `RequestError::NotSingleQuery` text
/// whose parentheses do not balance, since an unmatched `)` would close the enclosing
/// statement early. Comments after the statement but before its semicolon are kept.
fn single_statement(sql: &str) -> Result<&str, QueryError> {
    validate_sql(sql)?;
    let tokens = Tokenizer::new(&DuckDbTokens, sql)
        .tokenize_with_location()
        .map_err(ParserError::from)?;
    let position = |location: Location| {
        byte_offset(sql, location)
            .ok_or_else(|| QueryError::internal("SQL token position is outside the text"))
    };
    let unbalanced = || QueryError::from(crate::RequestError::NotSingleQuery);
    let (mut start, mut end, mut depth) = (None, sql.len(), 0_usize);
    for token in &tokens {
        match &token.token {
            Token::SemiColon if start.is_some() => {
                end = position(token.span.start)?;
                break;
            }
            Token::SemiColon | Token::Whitespace(_) => {}
            other => {
                if start.is_none() {
                    start = Some(position(token.span.start)?);
                }
                match other {
                    Token::LParen => depth += 1,
                    Token::RParen => depth = depth.checked_sub(1).ok_or_else(unbalanced)?,
                    _ => {}
                }
            }
        }
    }
    if depth > 0 {
        return Err(unbalanced());
    }
    let start = start.ok_or_else(unbalanced)?;
    sql.get(start..end)
        .ok_or_else(|| QueryError::internal("SQL statement bounds are not character boundaries"))
}

/// Byte offset in `sql` of a one-based tokenizer line and character column, or `None`
/// when the location lies outside the text.
fn byte_offset(sql: &str, location: Location) -> Option<usize> {
    let line = usize::try_from(location.line).ok()?.checked_sub(1)?;
    let column = usize::try_from(location.column).ok()?.checked_sub(1)?;
    let mut start = 0;
    for _ in 0..line {
        start += sql.get(start..)?.find('\n')? + 1;
    }
    let rest = sql.get(start..)?;
    rest.char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(rest.len()))
        .nth(column)
        .map(|index| start + index)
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

    /// The statement is cut from surrounding semicolons, whitespace and comments, keeps
    /// non-ASCII text intact and rejects parentheses that would escape the wrapper.
    #[test]
    fn single_statement_is_extracted() -> Result<(), QueryError> {
        use super::single_statement;
        assert_eq!(single_statement("SELECT 1;")?, "SELECT 1");
        assert_eq!(
            single_statement(";\n  -- note\n SELECT 'é;' AS \"ü\" -- tail\n; ;")?,
            "SELECT 'é;' AS \"ü\" -- tail\n"
        );
        assert_eq!(single_statement("FROM t /* x */")?, "FROM t /* x */");
        for sql in [
            "SELECT 1) TO 'x.csv' (FORMAT csv",
            "SELECT (1",
            "DELETE FROM t",
            // An E-string quote escape must not hide a closing parenthesis.
            r"SELECT E'\'' ) TO 'x.csv' (FORMAT csv); COPY (SELECT 1 --'",
        ] {
            assert!(single_statement(sql).is_err(), "{sql}");
        }
        assert_eq!(
            single_statement(r"SELECT E'it\'s;)' AS a;")?,
            r"SELECT E'it\'s;)' AS a"
        );
        Ok(())
    }

    /// E-strings are tokenized as DuckDB reads them: escaped quotes neither end the
    /// string nor hide a second statement, and DuckDB-only tokens are kept.
    #[test]
    fn escape_strings_are_tokenized_like_duckdb() -> Result<(), QueryError> {
        use super::validate_sql;
        validate_sql(r"SELECT E'it\'s' AS a, e'\\' AS b")?;
        validate_sql("SELECT 7 // 2, 1_000, 'a\\' AS plain /* /* nested */ */")?;
        for sql in [
            r"SELECT E'\'' AS a; COPY (SELECT 1) TO 'x.csv'; SELECT '' --'",
            r"SELECT E'\';' ; DELETE FROM t",
        ] {
            assert!(
                matches!(
                    validate_sql(sql),
                    Err(QueryError::Request(RequestError::NotSingleQuery))
                ),
                "{sql}"
            );
        }
        Ok(())
    }
}
