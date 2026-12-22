//! Shared data contracts, pagination and query backends for Rowglide.
//!
//! This crate contains no GUI objects. UI code consumes the exported model and
//! `Backend` interface; the application entry point selects a concrete backend.
//! DuckDB-specific connection, SQL and worker details remain internal.

mod backend;
mod dataset;
mod decoding;
mod default_app;
mod duckdb;
#[cfg(any(test, feature = "test-support"))]
mod mock;
mod model;
mod pagination;
pub use dataset::{DatasetSummary, MAX_DATASET_PARTS, dataset_bytes};
mod parquet;
pub use parquet::{ParquetSummary, SchemaRow};
mod stats;
pub use stats::{Bin, ColumnStats, HISTOGRAM_BINS, Histogram, TOP_VALUES, TopValue};
mod temporary;

pub use temporary::{DiskQuota, cleanup_temporary_storage};

pub use backend::{Backend, BatchCursor, Cancellation};
pub use default_app::{DefaultApp, DefaultAppError, DefaultAppOutcome};

mod error;
pub use duckdb::{DuckDbBackend, EngineLimits};
pub use error::{
    BoxedError, DatasetError, FileProblem, LimitError, Operation, QueryError, RequestError,
};
#[cfg(any(test, feature = "test-support"))]
pub use mock::{EMPTY_SQL, MockBackend, PREVIEW_SQL};
pub use model::{
    BrowseQuery, ExportFormat, Preview, Query, Sort, Source, SourceEncoding, SourceFormat,
    SqlQuery, TextEncoding,
};
pub use pagination::{BrowsePage, PageResult};

mod result;
pub use result::{
    CacheLimits, CacheUsage, QueryResult, ResultLimits, ResultPhase, ResultSnapshot, ResultStore,
    ResultUpdates,
};

mod clipboard;
pub use clipboard::{CopyError, CopyFormat, CopyLimits, serialize_cell};

mod recent;
pub use recent::{RecentError, RecentFiles};

mod update;
pub use update::{
    Asset, GitHubReleases, LATEST_RELEASE_URL, Release, ReleaseFeed, StagedUpdate, Unsupported,
    UpdateError, UpdateStatus, Version, check_for_update, cleanup_update_leftovers,
};

mod preferences;
pub use preferences::{Preferences, Setting, write_atomically};

mod filter;
pub use filter::{
    CompareOp, FilterCondition, FilterError, FilterGroup, FilterKind, FilterValue, ValueProblem,
    cell_filter_value, filter_data_type, filter_kind, filter_operators, parse_filter_value,
    validate_filters,
};
