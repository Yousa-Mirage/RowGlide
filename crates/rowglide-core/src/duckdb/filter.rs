//! Parameterized Browse predicates; source types alone determine SQL casts.

use super::sql::identifier;
use crate::filter::{TemporalMatch, TemporalPoint, temporal_match};
use crate::{
    BrowseQuery, CompareOp, FilterCondition, FilterError, FilterKind, FilterValue, QueryError,
    filter_data_type, filter_kind, validate_filters,
};
use arrow_schema::{DataType, Schema, TimeUnit};
use duckdb::types::Value;

/// Build AND clauses with matching parameters: the Quick Search, then each filter group.
/// Clauses combining alternatives with OR are parenthesized, so callers can join them.
/// Validation precedes construction; no user value or arbitrary type name becomes SQL text.
pub(super) fn predicates(
    query: &BrowseQuery,
    schema: &Schema,
) -> Result<(Vec<String>, Vec<Value>), QueryError> {
    let filters = validate_filters(schema, &query.filters)?;
    let mut clauses = Vec::new();
    let mut params = Vec::new();
    let search = query.search.trim();
    if !search.is_empty() {
        let columns = schema
            .fields()
            .iter()
            .filter(|field| filter_kind(field.data_type()) == Some(FilterKind::Text))
            .map(|field| format!("contains(lower({}), lower(?))", text(field.name())))
            .collect::<Vec<_>>();
        if columns.is_empty() {
            return Err(FilterError::NoTextColumns.into());
        }
        params.extend(columns.iter().map(|_| Value::Text(search.into())));
        clauses.push(format!("({})", columns.join(" OR ")));
    }
    for group in &filters {
        let mut alternatives = Vec::new();
        for condition in group.conditions() {
            let (sql, bound) = predicate(condition, schema)?;
            alternatives.push(sql);
            params.extend(bound);
        }
        clauses.push(if alternatives.len() > 1 {
            format!("({})", alternatives.join(" OR "))
        } else {
            alternatives.concat()
        });
    }
    Ok((clauses, params))
}

/// Render one validated condition with its bind values in order.
fn predicate(
    condition: &FilterCondition,
    schema: &Schema,
) -> Result<(String, Vec<Value>), QueryError> {
    let field = &schema.fields()[condition.column()];
    let name = if filter_kind(field.data_type()) == Some(FilterKind::Text) {
        text(field.name())
    } else {
        identifier(field.name())
    };
    let (op, value) = match condition {
        FilterCondition::IsNull { negated, .. } => {
            let not = if *negated { "NOT " } else { "" };
            return Ok((format!("{name} IS {not}NULL"), Vec::new()));
        }
        FilterCondition::Compare { op, value, .. } => (*op, value),
    };
    let data_type = filter_data_type(field.data_type());
    if let FilterValue::Date(literal)
    | FilterValue::Timestamp(literal)
    | FilterValue::Time(literal) = value
    {
        return temporal(&name, op, literal, data_type);
    }
    let (bound, expression) = parameter(value.clone(), data_type)?;
    let sql = match op {
        CompareOp::Contains => format!("contains(lower({name}), lower({expression}))"),
        CompareOp::StartsWith => format!("starts_with(lower({name}), lower({expression}))"),
        CompareOp::Like => format!("{name} LIKE {expression}"),
        CompareOp::EndsWith => format!("ends_with(lower({name}), lower({expression}))"),
        _ => format!("{name} {} {expression}", symbol(op)?),
    };
    Ok((sql, vec![bound]))
}

/// Quoted reference to text column `name` cast to VARCHAR.
///
/// Arrow reports UUID, ENUM, BIT and other DuckDB types as strings, but string functions
/// such as `lower` and comparisons with a text parameter only bind to VARCHAR. The cast
/// matches the displayed text and is free for columns that already are VARCHAR.
fn text(name: &str) -> String {
    format!("CAST({} AS VARCHAR)", identifier(name))
}

/// SQL comparison symbol of an ordering operator; text operators are rejected.
fn symbol(op: CompareOp) -> Result<&'static str, FilterError> {
    Ok(match op {
        CompareOp::Equals => "=",
        CompareOp::NotEquals => "!=",
        CompareOp::GreaterThan => ">",
        CompareOp::GreaterThanOrEqual => ">=",
        CompareOp::LessThan => "<",
        CompareOp::LessThanOrEqual => "<=",
        _ => return Err(FilterError::Operator),
    })
}

/// Bind a validated non-temporal literal with exact decimal conversion from its source type.
fn parameter(value: FilterValue, data_type: &DataType) -> Result<(Value, String), QueryError> {
    let mut expression = "?".to_owned();
    let value = match value {
        FilterValue::Text(value) => Value::Text(value),
        FilterValue::Integer(value) => Value::BigInt(value),
        FilterValue::Unsigned(value) => Value::UBigInt(value),
        FilterValue::Float(value) => Value::Double(value),
        FilterValue::Boolean(value) => Value::Boolean(value),
        FilterValue::Decimal(value) => {
            let (p, s) = match data_type {
                DataType::Decimal32(p, s)
                | DataType::Decimal64(p, s)
                | DataType::Decimal128(p, s)
                | DataType::Decimal256(p, s) => (*p, *s),
                _ => return Err(FilterError::ValueType.into()),
            };
            expression = format!("CAST(? AS DECIMAL({p},{s}))");
            Value::Text(value)
        }
        FilterValue::Date(_) | FilterValue::Timestamp(_) | FilterValue::Time(_) => {
            return Err(FilterError::ValueType.into());
        }
    };
    Ok((value, expression))
}

/// Compare temporal column `name` with a validated `literal` and return the clause with
/// its bind values in order.
///
/// Exact literals compare directly; coarser literals compare against the bounds of their
/// period (`[start, end)`), which keeps the column bare so Parquet statistics can prune
/// row groups. Time-of-day columns compare through `CAST(... AS TIME)` (or `TIME_NS`),
/// which is a no-op for TIME and yields the exported UTC time of day for TIMETZ, since
/// both reach Arrow as the same type. Bounds are bound as text and cast in SQL.
fn temporal(
    name: &str,
    op: CompareOp,
    literal: &str,
    data_type: &DataType,
) -> Result<(String, Vec<Value>), QueryError> {
    let (column, cast) = match data_type {
        DataType::Date32 | DataType::Date64 => (name.to_owned(), "DATE"),
        DataType::Timestamp(_, Some(_)) => (name.to_owned(), "TIMESTAMPTZ"),
        DataType::Timestamp(unit, None) => (
            name.to_owned(),
            match unit {
                TimeUnit::Second => "TIMESTAMP_S",
                TimeUnit::Millisecond => "TIMESTAMP_MS",
                TimeUnit::Microsecond => "TIMESTAMP",
                TimeUnit::Nanosecond => "TIMESTAMP_NS",
            },
        ),
        DataType::Time64(TimeUnit::Nanosecond) => (format!("CAST({name} AS TIME_NS)"), "TIME_NS"),
        DataType::Time32(_) | DataType::Time64(_) => (format!("CAST({name} AS TIME)"), "TIME"),
        _ => return Err(FilterError::ValueType.into()),
    };
    let zoned = matches!(data_type, DataType::Timestamp(_, Some(_)));
    let bind = |point: TemporalPoint| {
        Value::Text(match point {
            TemporalPoint::Date(date) => date.format("%Y-%m-%d").to_string(),
            TemporalPoint::DateTime(value) => format!(
                "{}{}",
                value.format("%Y-%m-%d %H:%M:%S%.f"),
                if zoned { "+00" } else { "" }
            ),
            TemporalPoint::Time(value) => value.format("%H:%M:%S%.f").to_string(),
        })
    };
    let compare = |symbol: &str| format!("{column} {symbol} CAST(? AS {cast})");
    let (start, end) = match temporal_match(data_type, literal)? {
        TemporalMatch::Exact(point) => return Ok((compare(symbol(op)?), vec![bind(point)])),
        TemporalMatch::Period { start, end } => (bind(start), end.map(bind)),
    };
    Ok(match (op, end) {
        (CompareOp::Equals, Some(end)) => (
            format!("({} AND {})", compare(">="), compare("<")),
            vec![start, end],
        ),
        (CompareOp::Equals, None) | (CompareOp::GreaterThanOrEqual, _) => {
            (compare(">="), vec![start])
        }
        (CompareOp::NotEquals, Some(end)) => (
            format!("({} OR {})", compare("<"), compare(">=")),
            vec![start, end],
        ),
        (CompareOp::NotEquals, None) | (CompareOp::LessThan, _) => (compare("<"), vec![start]),
        (CompareOp::GreaterThan, Some(end)) => (compare(">="), vec![end]),
        // Nothing lies after a period that runs to the end of the domain.
        (CompareOp::GreaterThan, None) => ("FALSE".into(), vec![]),
        (CompareOp::LessThanOrEqual, Some(end)) => (compare("<"), vec![end]),
        // Every non-null value lies before the end of such a period.
        (CompareOp::LessThanOrEqual, None) => (format!("{column} IS NOT NULL"), vec![]),
        _ => return Err(FilterError::Operator.into()),
    })
}
