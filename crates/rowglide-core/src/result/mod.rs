//! Memory-first SQL results with shared budgets, incremental spill and asynchronous rereads.

#[cfg(test)]
mod async_tests;
mod budget;
mod disk;
mod store;
#[cfg(test)]
mod tests;

use budget::MemoryCharge;
pub use budget::{CacheLimits, CacheUsage};
pub use store::ResultStore;

use crate::{Backend, Cancellation, Query, QueryError};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::SchemaRef;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use tokio::sync::{Semaphore, mpsc, watch};

mod reads;
use reads::PendingRead;

/// Independent coalescing subscription; it does not retain result files or worker state.
pub struct ResultUpdates {
    /// Each observer tracks its own unseen progress and cache changes.
    updates: watch::Receiver<()>,
    /// Result disposal ends observation even if blocking cleanup has not finished.
    shutdown: Cancellation,
}

impl ResultUpdates {
    /// Wait for a change, returning false when the owning result has been released.
    /// Subscribe before reading a snapshot to avoid missing concurrent updates.
    /// Cache reads also notify, even when row count and execution phase are unchanged.
    pub async fn changed(&mut self) -> bool {
        matches!(
            self.shutdown.until_cancelled(self.updates.changed()).await,
            Ok(Ok(()))
        )
    }
}

/// Resource limits for one retained SQL result, separate from DuckDB's execution budget.
#[derive(Clone, Copy)]
pub struct ResultLimits {
    /// Optional per-result memory ceiling, also subject to the store's shared budget.
    pub memory_bytes: usize,
    /// Optional per-result disk ceiling, also subject to the store's shared budget.
    pub disk_bytes: u64,
    /// Maximum segment-index entries, bounding metadata even for tiny batches.
    pub batches: usize,
}

impl Default for ResultLimits {
    /// Let the shared store govern bytes, while bounding each result to 65,536 segments.
    fn default() -> Self {
        Self {
            memory_bytes: usize::MAX,
            disk_bytes: u64::MAX,
            batches: 65536,
        }
    }
}

/// Explicit execution status; only Complete means all requested rows were generated.
///
/// Equality compares failures by identity: two `Failed` phases are equal only when they
/// share the same reported error.
#[derive(Clone, Debug)]
pub enum ResultPhase {
    /// Waiting for schema or continuously producing more rows.
    Running,
    /// Every row was retained in memory or on disk and the query cursor has been released.
    Complete,
    /// User interrupted execution; retained rows are a partial result.
    Cancelled,
    /// Query, storage or cache read failed; retained rows must not be presented as complete.
    /// The typed error is shared so every snapshot can localize the same cause.
    Failed(Arc<QueryError>),
}

impl PartialEq for ResultPhase {
    /// Compare phases by kind, and failures by the identity of their shared error.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Failed(left), Self::Failed(right)) => Arc::ptr_eq(left, right),
            (Self::Running, Self::Running)
            | (Self::Complete, Self::Complete)
            | (Self::Cancelled, Self::Cancelled) => true,
            _ => false,
        }
    }
}

impl Eq for ResultPhase {}

/// Cheap snapshot used by UI status and row-count updates without disk access.
#[derive(Clone)]
pub struct ResultSnapshot {
    /// Result schema once startup has produced it, including for empty results.
    pub schema: Option<SchemaRef>,
    /// Number of rows retained in memory or fully written to indexed disk segments.
    pub rows: usize,
    /// Current terminal or running state of the result.
    pub phase: ResultPhase,
    /// Retained cache bytes, excluding transport, decoding and inspector references.
    pub memory_bytes: usize,
    /// Bytes committed to indexed disk segments.
    pub disk_bytes: u64,
    /// Wall-clock time since the result started, measured when the snapshot is taken while
    /// running and frozen when the first terminal phase is published. It covers query
    /// execution, transfer and caching of every retained batch, not GUI rendering.
    pub elapsed: Duration,
}

/// One retained batch's row range and optional location in the private IPC file.
#[derive(Clone, Copy)]
struct Segment {
    /// First zero-based result row in this batch.
    start: usize,
    /// Number of rows in the batch.
    rows: usize,
    /// Whether this batch has a durable IPC copy and can be evicted.
    persisted: bool,
    /// Starting IPC stream offset.
    offset: u64,
    /// Length of the independent IPC stream.
    length: u64,
}

/// Mutable metadata and bounded LRU cache; no file I/O occurs while this lock is held.
struct State {
    /// Latest schema, counts and execution state.
    snapshot: ResultSnapshot,
    /// Increasing row ranges; binary search locates a batch for any generated row.
    segments: Vec<Segment>,
    /// Constant-time batch lookup; worker reclamation uses each entry's access stamp.
    cache: HashMap<usize, CachedBatch>,
    /// At most eight queued reads plus one in-progress read, deduplicated by segment index.
    pending: HashMap<usize, PendingRead>,
    /// Shared file lifetime, initialized lazily during worker-driven spill.
    disk: Option<Arc<disk::Disk>>,
    /// A failed read prevents repeated attempts from causing a render/error loop.
    read_error: Option<Arc<QueryError>>,
    /// New batches go directly to disk after the first memory-pressure spill.
    disk_mode: bool,
    /// Prevent retries after a partial write; existing memory-only rows remain intact.
    spill_failed: bool,
}

/// Worker-shared state that outlives the UI handle until background cleanup finishes.
struct Shared {
    /// Short critical sections around metadata and cache references.
    state: Mutex<State>,
    /// Coalesced revision notifications with independent observer cursors and no event backlog.
    updates: watch::Sender<()>,
    /// Execution cancellation; partial results remain readable afterward.
    cancel: Cancellation,
    /// Separate lifetime token for stopping cache reads when the result is released.
    shutdown: Cancellation,
    /// Immutable per-result resource budgets.
    limits: ResultLimits,
    /// Global coordination and accounting shared by all result handles.
    store: Arc<ResultStore>,
    /// Lazily opened writer; only accessed under the store's worker gate.
    writer: Mutex<Option<(std::fs::File, Arc<disk::Disk>)>>,
    /// Monotonic last-access stamp used to select a result for reclamation.
    touched: AtomicU64,
    /// When [`QueryResult::start`] accepted the query; the origin of `elapsed`.
    started: Instant,
}

/// An owned batch and its retained-memory reservation; shallow GUI clones are additional.
struct CachedBatch {
    /// Typed arrays shared with the table and inspector on demand.
    batch: RecordBatch,
    /// Dropping the entry releases its contribution to the global budget.
    charge: MemoryCharge,
    /// Logical last access used for batch eviction within a result.
    touched: u64,
}

impl Shared {
    /// Lock metadata, recovering its value if a previous worker panicked while holding it.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Wake every observer; each independently coalesces changes until it next polls.
    fn notify(&self) {
        self.updates.send_replace(());
    }

    /// Publish a terminal state without overwriting an earlier cancel or storage failure.
    /// The first terminal state also freezes the reported elapsed time.
    fn finish(&self, phase: ResultPhase) {
        let mut state = self.state();
        if state.snapshot.phase == ResultPhase::Running {
            state.snapshot.phase = phase;
            state.snapshot.elapsed = self.started.elapsed();
        }
        drop(state);
        self.notify();
    }
}

/// Readable SQL result whose writer runs continuously independently of scrolling.
///
/// Cloning an Arc around this handle preserves the file. Dropping its last owner
/// cancels generation and stops cache reads without joining the GUI thread. Disk
/// deletion occurs after workers release their references. Queries that fail or
/// are cancelled retain already committed rows with an explicit incomplete status.
pub struct QueryResult {
    /// Metadata and worker state retained until all operations have finished.
    shared: Arc<Shared>,
    /// Bounds explicit awaiting readers; excess requests fail instead of accumulating.
    read_waiters: Semaphore,
    /// Sole sender for bounded disk-read requests; dropping it wakes the idle reader.
    reads: mpsc::Sender<usize>,
}

impl QueryResult {
    /// Start writer/reader workers without performing file I/O on the caller's thread.
    /// Pass the same store for all tabs to enforce one shared budget.
    /// Returns an error for invalid budgets or thread startup; production failures
    /// appear in snapshots. The caller's token controls generation, not cache reads.
    pub fn start(
        store: Arc<ResultStore>,
        backend: Arc<dyn Backend>,
        query: Query,
        cancel: Cancellation,
        limits: ResultLimits,
    ) -> Result<Self, QueryError> {
        if limits.memory_bytes == 0 || limits.disk_bytes == 0 || limits.batches == 0 {
            return Err(crate::RequestError::NonPositiveBudget.into());
        }
        let (updates_tx, _) = watch::channel(());
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                snapshot: ResultSnapshot {
                    schema: None,
                    rows: 0,
                    phase: ResultPhase::Running,
                    memory_bytes: 0,
                    disk_bytes: 0,
                    elapsed: Duration::ZERO,
                },
                segments: Vec::new(),
                cache: HashMap::new(),
                pending: HashMap::new(),
                disk: None,
                read_error: None,
                disk_mode: false,
                spill_failed: false,
            }),
            updates: updates_tx,
            cancel,
            shutdown: Cancellation::default(),
            limits,
            touched: AtomicU64::new(store.tick()),
            store: store.clone(),
            writer: Mutex::new(None),
            started: Instant::now(),
        });
        store.register(&shared);
        let (reads, receiver) = mpsc::channel(8);
        let result = Self {
            shared: shared.clone(),
            read_waiters: Semaphore::new(8),
            reads,
        };
        let reader = shared.clone();
        thread::Builder::new()
            .name("result-reader".into())
            .spawn(move || read_worker(reader, receiver))?;
        thread::Builder::new()
            .name("result-writer".into())
            .spawn(move || {
                let outcome = write_result(&shared, backend, query);
                let phase = match outcome {
                    Ok(()) => ResultPhase::Complete,
                    Err(QueryError::Cancelled) => ResultPhase::Cancelled,
                    Err(error) => ResultPhase::Failed(Arc::new(error)),
                };
                shared.finish(phase);
            })?;
        Ok(result)
    }

    /// Clone lightweight progress metadata without waiting for disk or query execution.
    /// A running snapshot reports the time elapsed so far; a terminal one its frozen total.
    pub fn snapshot(&self) -> ResultSnapshot {
        let mut snapshot = self.shared.state().snapshot.clone();
        if snapshot.phase == ResultPhase::Running {
            snapshot.elapsed = self.shared.started.elapsed();
        }
        snapshot
    }

    /// Subscribe independently to future progress and cache changes, without retaining data.
    /// Call before taking the first snapshot; slow observers coalesce updates without
    /// consuming another observer's notification. Completion does not close cache updates.
    pub fn subscribe(&self) -> ResultUpdates {
        ResultUpdates {
            updates: self.shared.updates.subscribe(),
            shutdown: self.shared.shutdown.clone(),
        }
    }

    /// Cancel further generation while retaining committed rows for inspection.
    pub fn cancel(&self) {
        self.shared.cancel.cancel();
        self.shared.finish(ResultPhase::Cancelled);
    }

    /// Obtain a shared cached batch and batch-local row, or enqueue its asynchronous read.
    /// Never reads disk during rendering. The bounded queue deduplicates pending batches;
    /// a later render retries if the queue is full. Returned arrays may outlive eviction.
    ///
    /// Cloning the batch clones one `Arc` per column; per-cell rendering of wide results
    /// should use `Self::cell` instead.
    pub fn row(&self, row: usize) -> Option<(RecordBatch, usize)> {
        self.with_row(row, |batch, local| (batch.clone(), local))
    }

    /// Obtain one column of a cached row's batch and the batch-local row, cloning only
    /// that column's `Arc`. `None` when the row is not cached (its read is enqueued as
    /// in `Self::row`) or `column` is outside the schema.
    pub fn cell(&self, row: usize, column: usize) -> Option<(ArrayRef, usize)> {
        self.with_row(row, |batch, local| {
            Some((batch.columns().get(column)?.clone(), local))
        })
        .flatten()
    }

    /// Apply `read` to the cached batch holding `row` and the batch-local row under the
    /// state lock, or enqueue the batch's asynchronous read and return `None`. Marks the
    /// result and the batch as recently used. `read` must not block.
    fn with_row<T>(&self, row: usize, read: impl FnOnce(&RecordBatch, usize) -> T) -> Option<T> {
        self.shared
            .touched
            .store(self.shared.store.tick(), Ordering::Relaxed);
        let mut state = self.shared.state();
        let index = state
            .segments
            .partition_point(|segment| segment.start <= row)
            .checked_sub(1)?;
        let segment = state.segments[index];
        if row >= segment.start + segment.rows {
            return None;
        }
        if let Some(entry) = state.cache.get_mut(&index) {
            entry.touched = self.shared.store.tick();
            return Some(read(&entry.batch, row - segment.start));
        }
        if segment.persisted && state.read_error.is_none() {
            if let Some(pending) = state.pending.get_mut(&index) {
                pending.visible = true;
            } else if self.reads.try_send(index).is_ok() {
                state.pending.insert(
                    index,
                    PendingRead {
                        visible: true,
                        replies: Vec::new(),
                    },
                );
            }
        }
        None
    }
}

impl Drop for QueryResult {
    /// Stop background generation/read work; workers retain the file until they exit.
    fn drop(&mut self) {
        self.shared.cancel.cancel();
        self.shared.shutdown.cancel();
    }
}

/// Count unique backing allocations within a batch, including nested/null buffers.
/// IPC columns often share one allocation; Arrow's per-array size sum counts that
/// allocation repeatedly. Separate cached batches are conservatively charged separately.
fn buffer_bytes(batch: &RecordBatch) -> usize {
    let mut allocations = HashMap::<usize, usize>::new();
    let mut arrays = batch
        .columns()
        .iter()
        .map(|array| array.to_data())
        .collect::<Vec<_>>();
    let mut metadata = 0usize;
    while let Some(data) = arrays.pop() {
        metadata = metadata.saturating_add(size_of_val(&data));
        for buffer in data
            .buffers()
            .iter()
            .chain(data.nulls().map(|nulls| nulls.buffer()))
        {
            let bytes = buffer
                .capacity()
                .max(buffer.ptr_offset().saturating_add(buffer.len()));
            let entry = allocations
                .entry(buffer.data_ptr().as_ptr() as usize)
                .or_default();
            *entry = (*entry).max(bytes);
        }
        arrays.extend(data.child_data().iter().cloned());
    }
    allocations
        .values()
        .fold(metadata, |sum, bytes| sum.saturating_add(*bytes))
}

/// Pull the query cursor on this writer thread, pausing during cache reclamation.
///
/// The cursor's own bounded transport provides backpressure while the store spills or
/// evicts. Only fully retained batches become visible; storage failure preserves earlier
/// rows. The cursor is dropped here on every path, releasing engine resources.
fn write_result(
    shared: &Shared,
    backend: Arc<dyn Backend>,
    query: Query,
) -> Result<(), QueryError> {
    shared.cancel.check()?;
    let mut cursor = backend.query(query, shared.cancel.clone())?;
    shared.state().snapshot.schema = Some(cursor.schema());
    shared.notify();
    loop {
        shared.cancel.check()?;
        let Some(batch) = cursor.next_batch()? else {
            return Ok(());
        };
        if batch.num_rows() != 0 {
            shared.store.append(shared, batch)?;
            shared.notify();
        }
    }
}

/// Decode requested batches on the dedicated reader; shutdown interrupts idle waiting.
/// Decoding remains synchronous and bounded. Completion replies retain the exact batch
/// even if another worker evicts its cache entry before the waiting task resumes.
fn read_worker(shared: Arc<Shared>, mut receiver: mpsc::Receiver<usize>) {
    while let Ok(Some(index)) =
        futures_lite::future::block_on(shared.shutdown.until_cancelled(receiver.recv()))
    {
        reads::complete(&shared, index);
    }
    reads::fail_pending(&shared, Arc::new(QueryError::Cancelled));
}
