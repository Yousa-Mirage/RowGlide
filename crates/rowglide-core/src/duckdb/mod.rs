//! DuckDB implementation: file registry, SQL construction and bounded Arrow transport.
//!
//! Engine details stay private to this module. Callers construct `DuckDbBackend`
//! and execute operations through the shared `Backend` contract.

mod anchors;
mod database;
mod engine;
mod export;
mod filter;
mod freshness;
mod parquet;
mod reader;
mod sql;
mod stats;
mod stream;

pub use database::EngineLimits;
pub use engine::DuckDbBackend;

impl From<duckdb::Error> for crate::QueryError {
    /// Keep a DuckDB failure as the opaque source of an engine-independent engine error.
    fn from(error: duckdb::Error) -> Self {
        Self::Engine(Box::new(error))
    }
}

impl From<sqlparser::parser::ParserError> for crate::QueryError {
    /// Keep a SQL parser failure as the opaque source of an invalid-SQL error.
    fn from(error: sqlparser::parser::ParserError) -> Self {
        Self::Sql(Box::new(error))
    }
}

impl From<::parquet::errors::ParquetError> for crate::QueryError {
    /// Keep a Parquet footer failure as the opaque source of a file-format error.
    fn from(error: ::parquet::errors::ParquetError) -> Self {
        Self::Format(Box::new(error))
    }
}

/// Expose the real compiler to crate-level predicate equivalence tests only.
#[cfg(test)]
pub(crate) fn test_filter_sql(
    query: &crate::BrowseQuery,
    schema: &arrow_schema::Schema,
) -> Result<(String, Vec<duckdb::types::Value>), crate::QueryError> {
    let statement = sql::browse(query, schema, &sql::BrowseSource::view(), None)?;
    Ok((statement.sql, statement.params))
}
