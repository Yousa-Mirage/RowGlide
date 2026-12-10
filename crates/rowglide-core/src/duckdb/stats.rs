//! Column statistics over complete Browse and SQL results.
//!
//! A Browse request is summarized over the rows its search and filters select, ignoring
//! sort, Limit and Offset; each aggregate scans the source again, which projection
//! pushdown keeps to the one column. An SQL request runs the statement once into a
//! one-column temporary table of the private session, so every figure describes the
//! same result even when the statement is not deterministic, and the table disappears
//! with the session.

use super::{
    database::Database,
    engine::{self, FileSource},
    reader, sql,
    stream::Interrupt,
};
use crate::{
    BrowseQuery, Cancellation, ColumnStats, Query, QueryError, TopValue,
    stats::{BinPlan, StatsKind, TOP_VALUES},
};
use arrow_array::{
    Array, RecordBatch,
    cast::AsArray,
    types::{Float64Type, Int64Type},
};
use duckdb::{Connection, params_from_iter, types::Value};

/// Name of the summarized column inside every statistics statement.
const VALUE: &str = "v";

/// Compute statistics of result column `column` of `query` over `file`.
///
/// Runs on the calling thread under the engine's SQL lane, since an SQL request runs
/// the whole statement. Engine failures are classified like scan failures; cancellation
/// interrupts DuckDB and returns `QueryError::Cancelled`. A source that changed while
/// the statistics were computed fails with `QueryError::SourceChanged` instead of
/// mixing two versions.
pub(super) fn run(
    file: &FileSource,
    query: &Query,
    column: usize,
    cancel: &Cancellation,
    gate: &engine::Gate,
    database: &Database,
) -> Result<ColumnStats, QueryError> {
    match compute(file, query, column, cancel, gate, database) {
        Err(_) if cancel.check().is_err() => Err(QueryError::Cancelled),
        Err(error) => Err(engine::classify(
            error,
            &file.target,
            file.info.format,
            engine::Stage::Scan,
        )),
        Ok(stats) => Ok(stats),
    }
}

/// Compute the statistics without classifying errors; see `run`.
fn compute(
    file: &FileSource,
    query: &Query,
    column: usize,
    cancel: &Cancellation,
    gate: &engine::Gate,
    database: &Database,
) -> Result<ColumnStats, QueryError> {
    let _guard = engine::lock_engine(gate, engine::Work::Sql, cancel)?;
    file.ensure_current()?;
    // Order is irrelevant to statistics, so a Browse request drops its sort.
    let unordered = match query {
        Query::Browse(browse) => Query::Browse(BrowseQuery {
            sort: None,
            ..browse.clone()
        }),
        Query::Sql(_) => query.clone(),
    };
    let statement = sql::export(&unordered, &file.info.schema, &file.browse_source())?;
    let session = database.connect()?;
    let conn = &session.conn;
    let _interrupt = Interrupt::new(conn, cancel.clone())?;
    reader::register(
        conn,
        &file.target,
        file.info.format,
        file.csv.as_ref(),
        file.json,
        file.columns.as_deref(),
    )?;
    cancel.check()?;
    // Name result columns by position, so duplicate or odd names cannot matter.
    let aliases = (0..=column)
        .map(|index| format!("__rowglide_c{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let values = format!(
        "SELECT __rowglide_c{column} AS {VALUE} FROM ({}) AS __rowglide_rows({aliases})",
        statement.sql
    );
    let relation = Relation::new(conn, query, values, statement.params)?;
    cancel.check()?;
    let data_type = relation.data_type(conn)?;
    let kind = StatsKind::of(&data_type);
    let float = matches!(kind, StatsKind::Fractional { float: true });
    let finite = if float {
        format!("isfinite({VALUE})")
    } else {
        format!("{VALUE} IS NOT NULL")
    };
    let non_finite = if float {
        format!("count(*) FILTER (WHERE NOT isfinite({VALUE}))")
    } else {
        "0".into()
    };
    let (rows, non_null, distinct, non_finite) = relation.counts(
        conn,
        &format!("SELECT count(*), count({VALUE}), count(DISTINCT {VALUE}), {non_finite}"),
    )?;
    cancel.check()?;
    let mut range = None;
    let mut histogram = None;
    if kind != StatsKind::Other {
        let doubles = if kind.numeric() {
            format!(", min(CAST({VALUE} AS DOUBLE)), max(CAST({VALUE} AS DOUBLE))")
        } else {
            String::new()
        };
        let batches = relation.batches(
            conn,
            &format!("SELECT min({VALUE}), max({VALUE}){doubles}"),
            &format!("WHERE {finite}"),
            &[],
        )?;
        cancel.check()?;
        if let Some(batch) = batches.iter().find(|batch| batch.num_rows() > 0)
            && batch.column(0).is_valid(0)
        {
            range = Some((batch.column(0).slice(0, 1), batch.column(1).slice(0, 1)));
            let low = double(batch, 2);
            let high = double(batch, 3);
            if let (Some(low), Some(high)) = (low, high) {
                let plan = BinPlan::new(low, high, kind == StatsKind::Integer);
                let counts = relation.bins(conn, &plan, &finite)?;
                cancel.check()?;
                histogram = Some(plan.histogram(&counts, high));
            }
        }
    }
    let top = relation.top(conn)?;
    cancel.check()?;
    file.ensure_current()?;
    Ok(ColumnStats {
        data_type,
        rows,
        nulls: rows.saturating_sub(non_null),
        distinct,
        non_finite,
        range,
        top,
        histogram,
    })
}

/// The one-column relation statistics read, as SQL text with its bind values.
struct Relation {
    /// Parenthesized subquery or temporary table name producing column `VALUE`.
    from: String,
    /// Bind values of `from`, repeated for every statement that reads it.
    params: Vec<Value>,
}

impl Relation {
    /// Prepare the relation of `values` (which selects column `VALUE` using `params`).
    ///
    /// Browse requests read `values` directly; SQL requests run it once into a session
    /// temporary table. Blocking for SQL requests, which run the whole statement.
    fn new(
        conn: &Connection,
        query: &Query,
        values: String,
        params: Vec<Value>,
    ) -> Result<Self, QueryError> {
        match query {
            Query::Browse(_) => Ok(Self {
                from: format!("({values}) AS __rowglide_values"),
                params,
            }),
            Query::Sql(_) => {
                conn.prepare(&format!("CREATE TEMP TABLE __rowglide_values AS {values}"))?
                    .execute(params_from_iter(params.iter()))?;
                Ok(Self {
                    from: "__rowglide_values".into(),
                    params: vec![],
                })
            }
        }
    }

    /// Run `select` over the relation followed by `tail`, binding `leading` (values for
    /// placeholders in `select`) before the relation's own values, and collect the
    /// Arrow batches.
    fn batches(
        &self,
        conn: &Connection,
        select: &str,
        tail: &str,
        leading: &[Value],
    ) -> Result<Vec<RecordBatch>, QueryError> {
        let mut statement = conn.prepare(&format!("{select} FROM {} {tail}", self.from))?;
        let params = leading.iter().chain(self.params.iter());
        Ok(statement.query_arrow(params_from_iter(params))?.collect())
    }

    /// Arrow type of the relation's single column, read without producing rows.
    fn data_type(&self, conn: &Connection) -> Result<arrow_schema::DataType, QueryError> {
        let mut statement = conn.prepare(&format!("SELECT {VALUE} FROM {} LIMIT 0", self.from))?;
        let schema = statement
            .query_arrow(params_from_iter(self.params.iter()))?
            .get_schema();
        schema
            .fields()
            .first()
            .map(|field| field.data_type().clone())
            .ok_or_else(|| QueryError::internal("Column statistics relation has no column"))
    }

    /// Read the four integer aggregates of `select` (rows, non-null values, distinct
    /// values and non-finite values).
    fn counts(&self, conn: &Connection, select: &str) -> Result<(u64, u64, u64, u64), QueryError> {
        let mut statement = conn.prepare(&format!("{select} FROM {}", self.from))?;
        let counts = statement.query_row(params_from_iter(self.params.iter()), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        let count = |value: i64| u64::try_from(value).unwrap_or(0);
        Ok((
            count(counts.0),
            count(counts.1),
            count(counts.2),
            count(counts.3),
        ))
    }

    /// Count the values matching `finite` in each bin of `plan`, as (bin, count) pairs
    /// for the non-empty bins.
    fn bins(
        &self,
        conn: &Connection,
        plan: &BinPlan,
        finite: &str,
    ) -> Result<Vec<(usize, u64)>, QueryError> {
        let last = i64::try_from(plan.bins.saturating_sub(1)).unwrap_or(0);
        let batches = self.batches(
            conn,
            &format!(
                "SELECT greatest(least(CAST(floor((CAST({VALUE} AS DOUBLE) * 0.5 - ?) / ?) AS BIGINT), ?), 0) AS bin, count(*)"
            ),
            &format!("WHERE {finite} GROUP BY bin"),
            &[
                Value::Double(plan.half_start),
                Value::Double(plan.half_width),
                Value::BigInt(last),
            ],
        )?;
        let mut counts = Vec::new();
        for batch in &batches {
            let (Some(bins), Some(totals)) = (
                batch.column(0).as_primitive_opt::<Int64Type>(),
                batch.column(1).as_primitive_opt::<Int64Type>(),
            ) else {
                return Err(QueryError::internal(
                    "Histogram counts have an unexpected type",
                ));
            };
            for row in 0..batch.num_rows() {
                counts.push((
                    usize::try_from(bins.value(row)).unwrap_or(0),
                    u64::try_from(totals.value(row)).unwrap_or(0),
                ));
            }
        }
        Ok(counts)
    }

    /// Read the `TOP_VALUES` most common non-null values, most frequent first and equal
    /// counts in ascending value order.
    fn top(&self, conn: &Connection) -> Result<Vec<TopValue>, QueryError> {
        let batches = self.batches(
            conn,
            &format!("SELECT {VALUE}, count(*) AS n"),
            &format!(
                "WHERE {VALUE} IS NOT NULL GROUP BY {VALUE} ORDER BY n DESC, {VALUE} LIMIT {TOP_VALUES}"
            ),
            &[],
        )?;
        let mut top = Vec::new();
        for batch in &batches {
            let counts = batch
                .column(1)
                .as_primitive_opt::<Int64Type>()
                .ok_or_else(|| QueryError::internal("Value counts have an unexpected type"))?;
            for row in 0..batch.num_rows() {
                top.push(TopValue {
                    value: batch.column(0).slice(row, 1),
                    count: u64::try_from(counts.value(row)).unwrap_or(0),
                });
            }
        }
        Ok(top)
    }
}

/// The finite `DOUBLE` in the first row of column `index`, or `None` when it is null,
/// missing or not finite.
fn double(batch: &RecordBatch, index: usize) -> Option<f64> {
    let column = batch
        .columns()
        .get(index)?
        .as_primitive_opt::<Float64Type>()?;
    (!column.is_empty() && column.is_valid(0))
        .then(|| column.value(0))
        .filter(|value| value.is_finite())
}
