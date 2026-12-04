//! Bounded Arrow transport; cursor ownership controls worker lifetime.

use super::{
    database::Database,
    engine::{self, FileSource},
    sql,
};
use crate::{BatchCursor, Cancellation, Query, QueryError};
use arrow_array::RecordBatch;
use arrow_schema::SchemaRef;
use async_channel::{Receiver, Sender};
use duckdb::{Connection, params_from_iter};
use std::{
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};

/// Largest single engine batch forwarded to consumers, in Arrow buffer bytes.
const MAX_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// Owns a cancellation-monitor thread for one DuckDB connection.
///
/// Once cancellation is requested, repeated interrupts cover races between query
/// preparation and execution. Dropping the monitor stops and joins its thread.
pub(super) struct Interrupt {
    /// Separate monitor-shutdown flag; does not change the request cancellation token.
    stop: Cancellation,
    /// Owned monitor thread, taken and joined exactly once during drop.
    worker: Option<JoinHandle<()>>,
}

impl Interrupt {
    /// Await cancellation without polling, then repeat interrupts every 10 ms until stopped.
    ///
    /// The monitor owns an interrupt handle, not the connection. Returns a backend
    /// error if its thread cannot be created; its lifetime should stay within that of
    /// the query's connection.
    pub(super) fn new(conn: &Connection, cancel: Cancellation) -> Result<Self, QueryError> {
        let handle = conn.interrupt_handle();
        let stop = Cancellation::default();
        let done = stop.clone();
        let worker = thread::Builder::new()
            .name("duckdb-cancel".into())
            .spawn(move || {
                let requested =
                    futures_lite::future::block_on(done.until_cancelled(cancel.cancelled()));
                if requested.is_err() {
                    return;
                }
                // Repeat only after cancellation to cover DuckDB prepare/execute races.
                while done.check().is_ok() {
                    handle.interrupt();
                    thread::park_timeout(Duration::from_millis(10));
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Interrupt {
    /// Signal the interrupt monitor to stop and wait for its thread to finish.
    ///
    /// A thread panic is ignored during cleanup. Joining may briefly block, so the
    /// monitor is owned by background query work.
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

/// Worker-to-cursor protocol: schema first, followed by batches and a terminal event.
///
/// An explicit End distinguishes successful exhaustion from an unexpected channel
/// disconnection. Error carries execution or transport failures to the consumer.
enum Message {
    /// Initial result schema, sent before any row batches.
    Schema(SchemaRef),
    /// One owned typed batch handed from producer to consumer.
    Batch(RecordBatch),
    /// Successful query exhaustion; distinct from channel disconnection.
    End,
    /// Terminal query failure, including normalized cancellation errors.
    Error(QueryError),
}

/// Owns the receiving end of one query stream and the worker's lifetime.
///
/// Creation consumes the initial schema message. Subsequent pulls block for typed
/// batches; dropping the cursor cancels execution and joins the worker.
struct Cursor {
    /// Schema retained after the startup handshake consumes the Schema message.
    schema: SchemaRef,
    /// Removed before joining so a producer blocked on send can exit.
    receiver: Option<Receiver<Message>>,
    /// Shared token checked by receiving code and the query's interrupt monitor.
    cancel: Cancellation,
    /// Producer thread whose database session lives until it exits.
    worker: Option<JoinHandle<()>>,
    /// Set after an End or Error message; later pulls return no additional batch.
    ended: bool,
}

impl Cursor {
    /// Wait for a protocol message or cancellation with no timed receive loop.
    /// An unexpected disconnect remains an error, never successful EOF.
    fn receive(&self) -> Result<Message, QueryError> {
        let receiver = self.receiver.as_ref().ok_or(QueryError::Cancelled)?;
        futures_lite::future::block_on(self.cancel.until_cancelled(receiver.recv()))?.map_err(
            |_| QueryError::Internal("Query worker ended without a completion message".into()),
        )
    }
}

impl BatchCursor for Cursor {
    /// Clone the result schema received during startup, including for empty results.
    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }
    /// Return an unknown total because this streaming path does not run COUNT.
    fn total_rows(&self) -> Option<usize> {
        None
    }
    /// Receive the next Arrow batch or terminal event from the query worker.
    ///
    /// End returns `None`; a worker error is propagated once and also marks the cursor
    /// ended. Later pulls on an ended cursor return `None`, so consumers must retain
    /// the original error rather than treating a retry as successful completion.
    fn next_batch(&mut self) -> Result<Option<RecordBatch>, QueryError> {
        if self.ended {
            return Ok(None);
        }
        match self.receive()? {
            Message::Batch(batch) => Ok(Some(batch)),
            Message::End => {
                self.ended = true;
                Ok(None)
            }
            Message::Error(error) => {
                self.ended = true;
                Err(error)
            }
            Message::Schema(_) => Err(QueryError::Internal("Unexpected result schema".into())),
        }
    }
}

impl Drop for Cursor {
    /// Cancel unfinished execution, disconnect the receiver and join the query worker.
    /// Successful EOF must not set the caller's cancellation token.
    ///
    /// Disconnecting before joining releases a producer blocked on the bounded channel.
    /// Joining may block until DuckDB responds to interruption; drop this cursor off
    /// the GUI thread. Worker panics are ignored during cleanup.
    fn drop(&mut self) {
        if !self.ended {
            self.cancel.cancel();
        }
        // Disconnect first so a producer blocked by backpressure can exit.
        self.receiver.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Spawn a query worker and wait for its first schema or error message.
///
/// A capacity-one channel provides backpressure between production and consumption.
/// Returns an owned cursor only after schema arrival; thread creation, cancellation
/// and startup failures propagate after cleanup. Engine failures at any point of the
/// stream are classified as scan-time file problems (damaged Parquet pages, bad CSV
/// rows) and attributed to their dataset part when recognized. The caller must run in background
/// because waiting for schema and dropping a failed cursor can block.
pub(super) fn start(
    file: FileSource,
    query: Query,
    cancel: Cancellation,
    gate: Arc<engine::Gate>,
    database: Arc<Database>,
) -> Result<Box<dyn BatchCursor>, QueryError> {
    let (sender, receiver) = async_channel::bounded(1);
    let token = cancel.clone();
    // Kept to name damaged data and the failing part after `produce` consumed `file`.
    let (target, format) = (file.target.clone(), file.info.format);
    let worker = thread::Builder::new()
        .name("duckdb-query".into())
        .spawn(move || {
            if let Err(error) = produce(file, query, token.clone(), gate, &database, &sender) {
                let error = if token.check().is_err() {
                    QueryError::Cancelled
                } else {
                    engine::classify(error, &target, format, engine::Stage::Scan)
                };
                let _ = futures_lite::future::block_on(sender.send(Message::Error(error)));
            }
        })?;
    let mut cursor = Cursor {
        schema: Arc::new(arrow_schema::Schema::empty()),
        receiver: Some(receiver),
        cancel,
        worker: Some(worker),
        ended: false,
    };
    match cursor.receive()? {
        Message::Schema(schema) => {
            cursor.schema = schema;
            Ok(Box::new(cursor))
        }
        Message::Error(error) => Err(error),
        _ => Err(QueryError::Internal(
            "Query did not provide a schema".into(),
        )),
    }
}

/// Run one DuckDB query under the engine gate and send its Arrow result stream.
///
/// Owns its database session and interrupt monitor for the entire stream. Sends schema before batches, rejects any batch over 16 MiB and sends End
/// only on successful exhaustion. A disconnected batch receiver stops production;
/// other failures are returned to `start` for error delivery. Bounded sends may
/// block until the consumer advances or drops its cursor.
fn produce(
    file: FileSource,
    query: Query,
    cancel: Cancellation,
    gate: Arc<engine::Gate>,
    database: &Database,
    sender: &Sender<Message>,
) -> Result<(), QueryError> {
    // SQL streams use the SQL lane so they can never hold every engine slot.
    let work = match query {
        Query::Sql(_) => engine::Work::Sql,
        Query::Browse(_) => engine::Work::Short,
    };
    let _guard = engine::lock_engine(&gate, work, &cancel)?;
    file.ensure_current()?;
    let session = database.connect()?;
    let conn = &session.conn;
    let _interrupt = Interrupt::new(conn, cancel.clone())?;
    engine::register(
        conn,
        &file.target,
        file.info.format,
        file.types.as_deref(),
        file.columns.as_deref(),
    )?;
    let (sql, params) = sql::build(&query, &file.info.schema, &file.browse_source())?;
    cancel.check()?;
    let mut statement = conn.prepare(&sql)?;
    let batches = statement.stream_arrow(params_from_iter(params.iter()))?;
    send(sender, Message::Schema(batches.get_schema()), &cancel)?;
    for batch in batches {
        cancel.check()?;
        let batch = batch?;
        // Avoid retaining a single pathological batch beyond the preview budget.
        if batch.get_array_memory_size() > MAX_BATCH_BYTES {
            return Err(QueryError::from(crate::LimitError::Batch {
                bytes: MAX_BATCH_BYTES,
            }));
        }
        send(sender, Message::Batch(batch), &cancel)?;
    }
    file.ensure_current()?;
    send(sender, Message::End, &cancel)
}

/// Send one protocol message with backpressure, treating a departed consumer as cancellation.
/// Do not retain the failed send's payload; dropping it releases any Arrow buffers.
fn send(
    sender: &Sender<Message>,
    message: Message,
    cancel: &Cancellation,
) -> Result<(), QueryError> {
    futures_lite::future::block_on(cancel.until_cancelled(sender.send(message)))?
        .map_err(|_| QueryError::Cancelled)
}

#[cfg(test)]
mod tests {
    use super::{Cursor, Message, send};
    use crate::{BatchCursor, Cancellation, QueryError};
    use arrow_array::RecordBatch;
    use arrow_schema::Schema;
    use std::sync::Arc;

    /// Losing the consumer is cancellation at every send stage, including schema and EOF.
    #[test]
    fn departed_consumer_cancels_all_send_stages() {
        let schema = Arc::new(Schema::empty());
        for message in [
            Message::Schema(schema.clone()),
            Message::Batch(RecordBatch::new_empty(schema)),
            Message::End,
        ] {
            let (sender, receiver) = async_channel::bounded(1);
            drop(receiver);
            assert!(matches!(
                send(&sender, message, &Cancellation::default()),
                Err(QueryError::Cancelled)
            ));
        }
    }

    /// Losing the producer without a terminal event is a failure, never successful EOF.
    #[test]
    fn departed_producer_is_not_completion() {
        let (sender, receiver) = async_channel::bounded(1);
        drop(sender);
        let mut cursor = Cursor {
            schema: Arc::new(Schema::empty()),
            receiver: Some(receiver),
            cancel: Cancellation::default(),
            worker: None,
            ended: false,
        };
        assert!(matches!(cursor.next_batch(), Err(QueryError::Internal(_))));
    }
}
