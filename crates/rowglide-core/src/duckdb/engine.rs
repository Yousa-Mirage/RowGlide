//! Local-file registry and resource-limited DuckDB connections.

use super::{database::Database, freshness::FileStamp, parquet, sql, stream};
use crate::{
    Backend, BatchCursor, Cancellation, Query, QueryError, RequestError, Source, SourceFormat,
};
use duckdb::Connection;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::sync::{Semaphore, SemaphorePermit};

/// Registered local file metadata, including the source schema captured during inspection.
///
/// The canonical path identifies duplicate registrations. `info.schema` is a snapshot;
/// queries reopen the file, so later external modifications are not isolated.
#[derive(Clone)]
pub(super) struct FileSource {
    /// Stable registry handle and display metadata returned to callers.
    pub(super) info: Source,
    /// Canonical local path reused for each independent query scan.
    pub(super) path: PathBuf,
    /// Selected top-level names for every subsequent scan; None exposes the full file.
    pub(super) columns: Option<Arc<[String]>>,
    /// Metadata baseline captured before schema inspection.
    stamp: FileStamp,
    /// Shared with running workers; a detected change requires explicit reload.
    changed: Arc<AtomicBool>,
}

impl FileSource {
    /// Compare filesystem metadata without the engine gate, latching any failure or change.
    pub(super) fn changed(&self) -> bool {
        if FileStamp::read(&self.path).map_or(true, |stamp| stamp != self.stamp) {
            self.changed.store(true, Ordering::Relaxed);
        }
        self.changed.load(Ordering::Relaxed)
    }

    /// Reject reads of a changed source. This is a best-effort check, not a file lock.
    pub(super) fn ensure_current(&self) -> Result<(), QueryError> {
        if self.changed() {
            Err(QueryError::SourceChanged)
        } else {
            Ok(())
        }
    }
}

/// Number of engine operations (inspection or query) allowed to run at once.
///
/// Memory, threads and spill space are global to the shared database, so concurrency
/// does not multiply budgets. Two slots let SQL in different tabs run side by side; the
/// third is reserved for short work (see `SQL_SLOTS`).
const ENGINE_SLOTS: usize = 3;

/// Slots that SQL result streams may hold at once.
///
/// SQL streams can run for minutes, and a hidden tab keeps its SQL running. Keeping
/// this below `ENGINE_SLOTS` leaves a slot for opening files, listing columns and
/// Browse pages, so background SQL can never block them.
const SQL_SLOTS: usize = ENGINE_SLOTS - 1;

/// Which admission lane an engine operation uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Work {
    /// Bounded interactive work: inspection, column listing and Browse pages.
    Short,
    /// A user SQL stream whose duration and result size are unbounded.
    Sql,
}

/// FIFO engine admission shared by every operation of one backend.
pub(super) struct Gate {
    /// All engine operations; bounds concurrency to `ENGINE_SLOTS`.
    slots: Semaphore,
    /// Taken by SQL streams before a slot; bounds them to `SQL_SLOTS`.
    sql: Semaphore,
}

impl Default for Gate {
    /// Create a gate with `ENGINE_SLOTS` slots, of which `SQL_SLOTS` may run SQL.
    fn default() -> Self {
        Self {
            slots: Semaphore::new(ENGINE_SLOTS),
            sql: Semaphore::new(SQL_SLOTS),
        }
    }
}

/// Permits for one admitted engine operation; dropping it frees the slot and lane.
///
/// Field order matters: the slot is released before the SQL lane, so a queued short
/// operation is admitted before the next SQL stream claims the slot.
pub(super) struct Admission<'a> {
    /// The engine slot held for the operation's whole duration.
    _slot: SemaphorePermit<'a>,
    /// The SQL lane, held only by `Work::Sql`.
    _sql: Option<SemaphorePermit<'a>>,
}

/// Local-file registry and DuckDB query backend over one shared database.
///
/// Every operation uses its own connection to a shared in-memory database whose memory,
/// thread and spill budgets are global. A small engine gate bounds concurrent operations.
/// Queries scan the source file directly; the registry holds neither result buffers nor
/// live GUI objects.
pub struct DuckDbBackend {
    /// Stable source slots; closed entries are empty and IDs are never reused.
    files: Mutex<Vec<Option<FileSource>>>,
    /// Bounds concurrent operations, reserving a slot for short work, in FIFO order.
    gate: Arc<Gate>,
    /// Lazily opened shared database; query workers keep it alive while they run.
    database: Arc<Database>,
}

impl Default for DuckDbBackend {
    /// Create an empty registry; the database opens on the first engine operation.
    fn default() -> Self {
        Self {
            files: Mutex::new(Vec::new()),
            gate: Arc::new(Gate::default()),
            database: Arc::new(Database::default()),
        }
    }
}

impl DuckDbBackend {
    /// Inspect a stable file under the engine gate and atomically register or replace it.
    /// Reload failures preserve the prior descriptor, including its latched change flag.
    fn inspect(
        &self,
        path: &Path,
        cancel: Cancellation,
        replacing: Option<usize>,
        columns: Option<Arc<[String]>>,
    ) -> Result<Source, QueryError> {
        cancel.check()?;
        let path = if replacing.is_some() {
            path.to_owned()
        } else {
            path.canonicalize()?
        };
        if !path.is_file() {
            return Err(QueryError::from(RequestError::NotAFile));
        }
        let format = SourceFormat::from_path(&path)
            .ok_or_else(|| QueryError::from(RequestError::UnsupportedFormat))?;
        if let Some(file) = self
            .registry()?
            .iter()
            .flatten()
            .find(|file| file.path == path && replacing != Some(file.info.id))
        {
            return Ok(file.info.clone());
        }
        let _guard = lock_engine(&self.gate, Work::Short, &cancel)?;
        let stamp = FileStamp::read(&path)?;
        let session = self.database.connect()?;
        let conn = &session.conn;
        let _interrupt = stream::Interrupt::new(conn, cancel.clone())?;
        register(conn, &path, format, None)?;
        let mut statement = conn.prepare("SELECT * FROM current_file LIMIT 0")?;
        let schema = statement.stream_arrow([])?.get_schema();
        drop(statement);
        let (rows, parquet) = match format {
            SourceFormat::Parquet => {
                let (rows, summary) = parquet::summary(conn, schema.fields().len())?;
                (Some(rows), Some(summary))
            }
            SourceFormat::Csv => (None, None),
        };
        let schema = if let Some(names) = &columns {
            if names.is_empty() {
                return Err(QueryError::from(RequestError::NoColumnsSelected));
            }
            let mut seen = std::collections::HashSet::new();
            let indices = names
                .iter()
                .map(|name| {
                    let index = schema
                        .index_of(name)
                        .map_err(|_| RequestError::InvalidColumn(name.clone()))?;
                    if !seen.insert(index) {
                        return Err(RequestError::InvalidColumn(name.clone()).into());
                    }
                    Ok(index)
                })
                .collect::<Result<Vec<_>, QueryError>>()?;
            Arc::new(schema.project(&indices)?)
        } else {
            schema
        };
        cancel.check()?;
        if FileStamp::read(&path)? != stamp {
            return Err(QueryError::SourceChanged);
        }
        let mut files = self.registry()?;
        if replacing.is_some_and(|id| files.get(id).is_none_or(Option::is_none)) {
            return Err(QueryError::from(RequestError::SourceUnavailable));
        }
        if let Some(file) = files
            .iter()
            .flatten()
            .find(|file| file.path == path && replacing != Some(file.info.id))
        {
            return Ok(file.info.clone());
        }
        let info = Source {
            id: replacing.unwrap_or(files.len()),
            schema,
            schema_revision: replacing
                .and_then(|id| files[id].as_ref())
                .map_or(0, |old| old.info.schema_revision + 1),
            name: path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            ),
            path: Some(path.clone()),
            format,
            rows,
            parquet,
        };
        let file = Some(FileSource {
            info: info.clone(),
            path,
            columns,
            stamp,
            changed: Arc::new(AtomicBool::new(false)),
        });
        if let Some(id) = replacing {
            if let Some(old) = &files[id] {
                old.changed.store(true, Ordering::Relaxed);
            }
            files[id] = file;
        } else {
            files.push(file);
        }
        Ok(info)
    }

    /// Lock the file registry, reporting poison without retaining a borrowed lock guard.
    /// Typed I/O and engine errors bypass this boundary and propagate unchanged.
    fn registry(&self) -> Result<MutexGuard<'_, Vec<Option<FileSource>>>, QueryError> {
        self.files
            .lock()
            .map_err(|_| QueryError::Internal("File registry lock was poisoned".into()))
    }
}

/// Expose a local file as the connection-local `current_file` view.
///
/// Binds the UTF-8 path through a DuckDB variable rather than SQL interpolation.
/// The format selects the reader: Parquet uses `read_parquet`; CSV uses bounded
/// automatic inference over the first 20,480 rows. `columns` projects the view to the
/// named top-level columns in the given order, each quoted as an identifier.
/// Returns errors for non-UTF-8 paths or reader/view setup.
pub(super) fn register(
    conn: &Connection,
    path: &Path,
    format: SourceFormat,
    columns: Option<&[String]>,
) -> Result<(), QueryError> {
    let path = path
        .to_str()
        .ok_or_else(|| QueryError::from(RequestError::NonUtf8Path))?;
    conn.execute("SET VARIABLE source_path = ?", [path])?;
    let projection = columns.map_or_else(
        || "*".to_owned(),
        |names| {
            names
                .iter()
                .map(|name| sql::identifier(name))
                .collect::<Vec<_>>()
                .join(", ")
        },
    );
    let reader = match format {
        SourceFormat::Parquet => "read_parquet(getvariable('source_path'))",
        SourceFormat::Csv => "read_csv(getvariable('source_path'), sample_size=20480)",
    };
    Ok(conn.execute_batch(&format!(
        "CREATE TEMP VIEW current_file AS SELECT {projection} FROM {reader}"
    ))?)
}

/// Await FIFO engine admission or cancellation without opening a connection while queued.
/// A cancellation observed alongside acquisition wins, and drops any acquired permit.
/// Inspection, column listing and query execution share the same `ENGINE_SLOTS` permits.
async fn acquire_engine<'a>(
    gate: &'a Semaphore,
    cancel: &Cancellation,
) -> Result<SemaphorePermit<'a>, QueryError> {
    let permit = cancel
        .until_cancelled(gate.acquire())
        .await?
        .map_err(|_| QueryError::Internal("Engine admission queue closed".into()))?;
    cancel.check()?;
    Ok(permit)
}

/// Admit `work` through the SQL lane (for `Work::Sql`) and then an engine slot.
///
/// SQL waits for its lane before queuing for a slot, so at most `SQL_SLOTS` slots are
/// ever held by SQL and short work always has one. Cancellation while queued at either
/// step returns `QueryError::Cancelled` and releases anything already acquired.
async fn admit<'a>(
    gate: &'a Gate,
    work: Work,
    cancel: &Cancellation,
) -> Result<Admission<'a>, QueryError> {
    let sql = match work {
        Work::Short => None,
        Work::Sql => Some(acquire_engine(&gate.sql, cancel).await?),
    };
    let slot = acquire_engine(&gate.slots, cancel).await?;
    Ok(Admission {
        _slot: slot,
        _sql: sql,
    })
}

/// Bridge the synchronous backend contract to event-driven engine admission.
/// Call only from existing background workers: the thread parks while Tokio's
/// semaphore awaits a permit or cancellation; no timer or Tokio runtime is needed.
pub(super) fn lock_engine<'a>(
    gate: &'a Gate,
    work: Work,
    cancel: &Cancellation,
) -> Result<Admission<'a>, QueryError> {
    futures_lite::future::block_on(admit(gate, work, cancel))
}

impl Backend for DuckDbBackend {
    /// Clone the registered-source metadata under the registry lock.
    ///
    /// Returns an empty snapshot if the registry mutex is poisoned; no file inspection
    /// or query execution is performed here.
    fn sources(&self) -> Vec<Source> {
        self.files.lock().map_or_else(
            |_| vec![],
            |files| {
                files
                    .iter()
                    .flatten()
                    .map(|file| file.info.clone())
                    .collect()
            },
        )
    }

    /// Canonicalize, validate and inspect a CSV/Parquet path before registering it.
    ///
    /// Duplicate canonical paths reuse their existing ID. New files are inspected under
    /// the engine gate using a zero-row query to obtain schema without counting rows.
    /// The registry is checked again before insertion to handle concurrent opens.
    /// Errors include unsupported formats, missing files, cancellation and DuckDB
    /// inspection failures. Parquet totals come from the footer; CSV totals remain unknown.
    fn open(&self, path: &Path, cancel: Cancellation) -> Result<Source, QueryError> {
        self.inspect(path, cancel, None, None)
    }

    /// Read top-level names under the engine gate without registering the file.
    ///
    /// Uses the same reader and view as `open`, so duplicate or unusual names match the
    /// columns `open_columns` will later resolve. Errors for unsupported formats,
    /// missing files, cancellation and reader failures.
    fn columns(&self, path: &Path, cancel: &Cancellation) -> Result<Vec<String>, QueryError> {
        cancel.check()?;
        let path = path.canonicalize()?;
        let format = SourceFormat::from_path(&path).ok_or(RequestError::UnsupportedFormat)?;
        let _guard = lock_engine(&self.gate, Work::Short, cancel)?;
        let session = self.database.connect()?;
        let conn = &session.conn;
        let _interrupt = stream::Interrupt::new(conn, cancel.clone())?;
        register(conn, &path, format, None)?;
        let mut stmt = conn.prepare("SELECT * FROM current_file LIMIT 0")?;
        let schema = stmt.stream_arrow([])?.get_schema();
        cancel.check()?;
        Ok(schema.fields().iter().map(|f| f.name().clone()).collect())
    }

    /// Validate selected names against fresh metadata before publishing the projected source.
    /// A new file is registered under a new ID; an open file keeps its ID and is replaced.
    fn open_columns(
        &self,
        path: &Path,
        columns: Vec<String>,
        cancel: Cancellation,
    ) -> Result<Source, QueryError> {
        let canonical = path.canonicalize()?;
        let existing = self
            .registry()?
            .iter()
            .flatten()
            .find(|file| file.path == canonical)
            .map(|file| file.info.id);
        self.inspect(&canonical, cancel, existing, Some(columns.into()))
    }

    /// Check the registered fingerprint without blocking on DuckDB execution.
    fn source_changed(&self, source: usize) -> Result<bool, QueryError> {
        let file = self.registry()?.get(source).and_then(Clone::clone);
        Ok(file.is_some_and(|file| file.changed()))
    }

    /// Inspect into a fresh descriptor; commit only if the old source remains registered.
    fn reload(&self, source: usize, cancel: Cancellation) -> Result<Source, QueryError> {
        let file = self
            .registry()?
            .get(source)
            .and_then(Clone::clone)
            .ok_or_else(|| QueryError::from(RequestError::SourceUnavailable))?;
        self.inspect(&file.path, cancel, Some(source), file.columns)
    }

    /// Remove registry metadata without taking the engine gate or touching the file.
    /// Existing workers own cloned source descriptors; their cancellation is independent.
    /// Slots are not reused, so late work cannot resolve an old ID to a newly opened file.
    fn close(&self, source: usize) -> Result<(), QueryError> {
        if let Some(slot) = self.registry()?.get_mut(source) {
            *slot = None;
        }
        Ok(())
    }

    /// Decode the bounded footer schema without waiting for running data queries.
    /// Uses its own cancellation token and footer reader, so detail failures do not replace
    /// user data. Fingerprint checks reject details from an externally changed source.
    fn schema_details(
        &self,
        source: usize,
        cancel: Cancellation,
    ) -> Result<Vec<crate::SchemaRow>, QueryError> {
        cancel.check()?;
        let file = self
            .registry()?
            .get(source)
            .and_then(Clone::clone)
            .ok_or_else(|| QueryError::from(RequestError::SourceUnavailable))?;
        if file.info.parquet.is_none() {
            return Err(QueryError::from(RequestError::Unsupported(
                crate::Operation::Metadata,
            )));
        }
        // The footer is read with the Parquet reader, not DuckDB, so no engine slot is taken.
        file.ensure_current()?;
        let result = parquet::schema(&file.path, &cancel);
        cancel.check()?;
        file.ensure_current()?;
        result
    }

    /// Resolve a registered source and start its background Arrow stream.
    ///
    /// Returns an error for cancellation, an unavailable source or stream startup
    /// failure. Startup waits for the result schema, so this method must run off the
    /// GUI thread even though execution owns a separate worker.
    fn query(
        &self,
        query: Query,
        cancel: Cancellation,
    ) -> Result<Box<dyn BatchCursor>, QueryError> {
        cancel.check()?;
        let file = self
            .registry()?
            .get(query.source())
            .and_then(Clone::clone)
            .ok_or_else(|| QueryError::from(RequestError::SourceUnavailable))?;
        if let Query::Browse(browse) = &query
            && browse.schema_revision != file.info.schema_revision
        {
            return Err(crate::FilterError::SchemaChanged.into());
        }
        stream::start(
            file,
            query,
            cancel,
            self.gate.clone(),
            self.database.clone(),
        )
    }
}

#[cfg(test)]
mod admission_tests {
    use super::{Gate, Work, acquire_engine, admit};
    use crate::{Cancellation, QueryError};
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    use tokio::sync::Semaphore;

    /// Queue order is FIFO, a cancelled head releases its place, and permits return on drop.
    #[test]
    fn queued_cancellation_preserves_fifo_and_permits() -> Result<(), QueryError> {
        let gate = Semaphore::new(1);
        let owner_cancel = Cancellation::default();
        let owner = futures_lite::future::block_on(acquire_engine(&gate, &owner_cancel))?;
        let cancelled = Cancellation::default();
        let later = Cancellation::default();
        let mut first = pin!(acquire_engine(&gate, &cancelled));
        let mut second = pin!(acquire_engine(&gate, &later));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        cancelled.cancel();
        assert!(matches!(
            first.as_mut().poll(&mut cx),
            Poll::Ready(Err(QueryError::Cancelled))
        ));
        assert!(second.as_mut().poll(&mut cx).is_pending());
        drop(owner);
        let next = futures_lite::future::block_on(second)?;
        assert_eq!(gate.available_permits(), 0);
        drop(next);
        assert_eq!(gate.available_permits(), 1);
        assert!(matches!(
            futures_lite::future::block_on(acquire_engine(&gate, &cancelled)),
            Err(QueryError::Cancelled)
        ));
        assert_eq!(gate.available_permits(), 1);
        Ok(())
    }

    /// SQL streams can never hold every slot: an extra SQL waits while short work still runs,
    /// and a SQL stream cancelled while queued for its lane leaves the gate unchanged.
    #[test]
    fn sql_streams_leave_a_slot_for_short_work() -> Result<(), QueryError> {
        let gate = Gate::default();
        let cancel = Cancellation::default();
        let mut running = (0..super::SQL_SLOTS)
            .map(|_| futures_lite::future::block_on(admit(&gate, Work::Sql, &cancel)))
            .collect::<Result<Vec<_>, _>>()?;
        let mut second = pin!(admit(&gate, Work::Sql, &cancel));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        // Short work is admitted at once although a SQL stream is queued.
        let short = futures_lite::future::block_on(admit(&gate, Work::Short, &cancel))?;
        drop(short);
        assert!(second.as_mut().poll(&mut cx).is_pending());

        let abandoned = Cancellation::default();
        let mut third = pin!(admit(&gate, Work::Sql, &abandoned));
        assert!(third.as_mut().poll(&mut cx).is_pending());
        abandoned.cancel();
        assert!(matches!(
            third.as_mut().poll(&mut cx),
            Poll::Ready(Err(QueryError::Cancelled))
        ));

        running.pop();
        drop(futures_lite::future::block_on(second)?);
        drop(running);
        assert_eq!(gate.slots.available_permits(), super::ENGINE_SLOTS);
        assert_eq!(gate.sql.available_permits(), super::SQL_SLOTS);
        Ok(())
    }

    /// An available permit is reserved for the oldest live waiter even if a newer one polls first.
    #[test]
    fn admission_does_not_overtake_older_waiter() -> Result<(), QueryError> {
        let gate = Semaphore::new(1);
        let cancel = Cancellation::default();
        let owner = futures_lite::future::block_on(acquire_engine(&gate, &cancel))?;
        let mut first = pin!(acquire_engine(&gate, &cancel));
        let mut second = pin!(acquire_engine(&gate, &cancel));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        drop(owner);
        assert!(second.as_mut().poll(&mut cx).is_pending());
        let first = futures_lite::future::block_on(first)?;
        assert!(second.as_mut().poll(&mut cx).is_pending());
        drop(first);
        drop(futures_lite::future::block_on(second)?);
        assert_eq!(gate.available_permits(), 1);
        Ok(())
    }
}
