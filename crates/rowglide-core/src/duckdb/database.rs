//! One shared in-memory DuckDB database with global memory, thread and spill budgets.
//!
//! Every engine operation uses its own cloned connection, so connection-local state such
//! as the `current_file` temporary view and the bound source path never leaks between
//! requests, while budgets and DuckDB's Parquet metadata cache are shared.

use crate::QueryError;
use duckdb::{Config, Connection};
use std::{
    sync::{Arc, Mutex},
    thread,
};

/// Spill budget shared by all concurrent operations of one backend.
const MAX_SPILL: &str = "2GB";

/// Smallest engine memory budget, in bytes, whatever the detected RAM.
const MIN_ENGINE_MEMORY: u64 = 512 << 20;

/// Engine memory budget, in bytes, used when system RAM could not be detected.
///
/// Large enough for the read buffers of long-line CSV/TSV scans (each just above the
/// 1 GiB line limit) on a few threads.
const FALLBACK_ENGINE_MEMORY: u64 = 2 << 30;

/// DuckDB engine budgets shared by every operation of one backend.
///
/// The memory budget is a ceiling DuckDB enforces on its own allocations (scan buffers,
/// sorts, aggregates), not a reservation; it excludes the SQL result cache. Operations
/// exceeding it spill to the bounded temporary directory or fail with an engine
/// out-of-memory error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineLimits {
    /// Maximum bytes DuckDB may allocate across all concurrent operations.
    pub memory_bytes: u64,
}

impl EngineLimits {
    /// Use three quarters of the detected RAM, at least 512 MiB.
    ///
    /// `None` or zero (RAM detection failed) uses 2 GiB, enough for long-line scans.
    pub fn for_total_memory(total: Option<u64>) -> Self {
        let memory_bytes = total
            .filter(|bytes| *bytes > 0)
            .map_or(FALLBACK_ENGINE_MEMORY, |bytes| {
                (bytes / 4 * 3).max(MIN_ENGINE_MEMORY)
            });
        Self { memory_bytes }
    }

    /// DuckDB setting text for the memory budget, rounded down to whole MiB.
    fn memory_setting(self) -> String {
        format!("{}MiB", (self.memory_bytes >> 20).max(1))
    }
}

impl Default for EngineLimits {
    /// Use the fallback budget for an application that has not detected system RAM.
    fn default() -> Self {
        Self::for_total_memory(None)
    }
}

/// Root database connection plus the leased spill directory it writes to.
///
/// Field order matters: the connection closes before the spill directory is released.
struct Root {
    /// Configured root connection; operations use clones of it, never this handle.
    /// Guarded because DuckDB connections may move between threads but not be shared.
    connection: Mutex<Connection>,
    /// Leased spill directory; dropped only after every connection using it has closed.
    _spill: crate::temporary::Directory,
}

/// Lazily opened shared database owned by one backend instance.
///
/// Opening is deferred to the first engine operation so constructing a backend performs
/// no I/O. Each `Session` keeps the root alive, so the spill directory outlives any
/// in-flight query even if the backend is dropped first.
pub(super) struct Database {
    /// Root created on first use; `None` until then.
    root: Mutex<Option<Arc<Root>>>,
    /// Budgets the root is opened with.
    limits: EngineLimits,
}

/// One operation's private connection to the shared database.
///
/// Field order matters: the connection closes before this session's root reference.
pub(super) struct Session {
    /// Connection with its own temporary views and variables.
    pub(super) conn: Connection,
    /// Keeps the database and spill directory alive while the connection is open.
    _root: Arc<Root>,
}

impl Database {
    /// Create an unopened database that will apply `limits` when first used.
    pub(super) fn new(limits: EngineLimits) -> Self {
        Self {
            root: Mutex::new(None),
            limits,
        }
    }

    /// Clone a fresh connection, opening the configured root database on first use.
    ///
    /// Blocking; call off the GUI thread. Returns errors for spill-directory creation,
    /// DuckDB configuration, or connection cloning.
    pub(super) fn connect(&self) -> Result<Session, QueryError> {
        let mut root = self
            .root
            .lock()
            .map_err(|_| QueryError::internal("DuckDB root lock was poisoned"))?;
        if root.is_none() {
            *root = Some(Arc::new(open_root(self.limits)?));
        }
        let root = root
            .as_ref()
            .ok_or_else(|| QueryError::internal("DuckDB root was not initialized"))?
            .clone();
        let conn = root
            .connection
            .lock()
            .map_err(|_| QueryError::internal("DuckDB root connection lock was poisoned"))?
            .try_clone()?;
        Ok(Session { conn, _root: root })
    }
}

/// Open the in-memory root database with bounded, globally shared resources.
///
/// Uses up to four threads, the engine memory of `limits` and a 2 GB spill budget in a
/// leased directory managed by the temporary module. Preserves source insertion order,
/// enables DuckDB's Parquet metadata cache and disables automatic extension
/// loading/installing.
fn open_root(limits: EngineLimits) -> Result<Root, QueryError> {
    let spill = crate::temporary::Directory::create()?;
    let threads = thread::available_parallelism().map_or(2, |n| n.get().min(4));
    let config = Config::default()
        .max_memory(&limits.memory_setting())?
        .threads(threads as i64)?
        .enable_autoload_extension(false)?
        .with("autoinstall_known_extensions", "false")?
        .with("temp_directory", spill.path().to_string_lossy())?
        .with("max_temp_directory_size", MAX_SPILL)?
        .with("preserve_insertion_order", "true")?;
    let connection = Connection::open_in_memory_with_flags(config)?;
    // An extension option: it exists only after open, and GLOBAL reaches every clone.
    connection.execute_batch("SET GLOBAL parquet_metadata_cache = true")?;
    Ok(Root {
        connection: Mutex::new(connection),
        _spill: spill,
    })
}

#[cfg(test)]
mod tests {
    use super::{Database, EngineLimits};
    use crate::QueryError;

    /// The engine budget is three quarters of RAM with a floor, and a fallback when RAM
    /// is unknown.
    #[test]
    fn engine_memory_scales_with_ram() {
        let memory = |total| EngineLimits::for_total_memory(total).memory_bytes;
        assert_eq!(memory(Some(16 << 30)), 12 << 30);
        assert_eq!(memory(Some(1 << 30)), 768 << 20);
        assert_eq!(memory(Some(512 << 20)), 512 << 20);
        assert_eq!(memory(Some(0)), 2 << 30);
        assert_eq!(memory(None), 2 << 30);
        assert_eq!(EngineLimits::default().memory_setting(), "2048MiB");
    }

    /// Sessions share one database but keep temporary views and variables private.
    #[test]
    fn sessions_isolate_connection_state() -> Result<(), QueryError> {
        let database = Database::new(EngineLimits {
            memory_bytes: 3 << 30,
        });
        let first = database.connect()?;
        let second = database.connect()?;
        first.conn.execute("SET VARIABLE source_path = 'a'", [])?;
        second.conn.execute("SET VARIABLE source_path = 'b'", [])?;
        first
            .conn
            .execute_batch("CREATE TEMP VIEW current_file AS SELECT 1 AS x")?;
        second
            .conn
            .execute_batch("CREATE TEMP VIEW current_file AS SELECT 2 AS x")?;
        let read = |session: &super::Session| -> Result<(String, i64), QueryError> {
            Ok(session.conn.query_row(
                "SELECT getvariable('source_path'), x FROM current_file",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        };
        assert_eq!(read(&first)?, ("a".into(), 1));
        assert_eq!(read(&second)?, ("b".into(), 2));
        // Global budgets configured on the root apply to every cloned session.
        let (memory, cache): (String, bool) = second.conn.query_row(
            "SELECT current_setting('max_memory'), current_setting('parquet_metadata_cache')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(memory, "3.0 GiB");
        assert!(cache);
        Ok(())
    }
}
