use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use thiserror::Error;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::time::{Instant, timeout_at};

use super::{
    AcceptedHello, Codec, CommitState, CommitToken, Connection, ConnectionError, DataColumn,
    DataParams, DataRequestError, DataResult, DataStats, DataValue, Kind, QueryCancellation,
    Request, control, encode_parallel_operation, encode_parallel_read, next_request_id,
};

mod driver;
mod transport;
use transport::Transport;

/// A shared read request failed before or during its exchange.
#[derive(Debug, Error)]
pub enum SharedReadError {
    /// The negotiated client credit budget is fully reserved.
    #[error("the shared read connection already has {limit} requests admitted")]
    AtCapacity { limit: usize },
    /// An error scoped to one operation or produced locally.
    #[error(transparent)]
    Connection(#[from] ConnectionError),
    /// The transport failed. All admitted reads share this error.
    #[error(transparent)]
    Transport(Arc<ConnectionError>),
}

/// A standalone write on a shared connection did not return a complete result.
#[derive(Debug, Error)]
pub enum SharedWriteError {
    /// There is already a write queued or awaiting terminal or cancellation replies.
    #[error("the shared connection already has a write in progress")]
    WriteInProgress,
    /// All shared request slots are reserved. Nothing was sent.
    #[error("the shared connection already has {limit} requests admitted")]
    AtCapacity { limit: usize },
    /// The request could not be submitted to the transport.
    #[error("the shared write was not sent: {0}")]
    NotSent(#[from] ConnectionError),
    /// A validated terminal error, including any commit information.
    #[error("the bridge returned an error for the shared write")]
    Request(Box<DataRequestError>),
    /// The terminal result confirms the outcome and includes the bounded
    /// prefix of returned rows, up to 1,024 rows and 1 MiB of frames.
    #[error("the shared write result exceeded the materialization limit")]
    ResultLimit(Box<DataResult>),
    /// The request reached the transport but its terminal result was lost.
    #[error("the outcome of the shared write is unknown: {0}")]
    OutcomeUnknown(Arc<ConnectionError>),
}

/// Cloneable handle for independent inline operations through one bridge.
///
/// Each task may open and consume its own stream. Call [Self::close] to
/// shut down the bridge for all handles. Dropping every handle and stream
/// also starts EOF shutdown.
#[derive(Clone)]
pub struct SharedReadConnection {
    session: Arc<Session>,
}

struct Session {
    hello: AcceptedHello,
    ids: Arc<AtomicU64>,
    slots: Arc<Semaphore>,
    writer: Arc<Semaphore>,
    status_slot: Arc<Semaphore>,
    capacity: usize,
    commands: mpsc::Sender<Command>,
    cancelled: Arc<Notify>,
    stop: watch::Sender<bool>,
    done: watch::Receiver<Option<Result<(), Arc<ConnectionError>>>>,
}

struct DriverConfig {
    codec: Codec,
    limit: u32,
    close_timeout: Duration,
    ids: Arc<AtomicU64>,
    cancelled: Arc<Notify>,
}

enum Command {
    Open {
        id: u64,
        frame: Vec<u8>,
        output: mpsc::Sender<Event>,
        permit: Arc<OwnedSemaphorePermit>,
        cancel: Arc<AtomicBool>,
        deadline: Option<Instant>,
    },
    Exec {
        id: u64,
        frame: Vec<u8>,
        request: WriteRequest,
        submitted: Arc<AtomicBool>,
        deadline: Option<Instant>,
    },
    CommitStatus {
        id: u64,
        frame: Vec<u8>,
        output: oneshot::Sender<Result<CommitState, SharedReadError>>,
        permit: OwnedSemaphorePermit,
    },
    Credit {
        id: u64,
        bytes: usize,
    },
}

struct WriteRequest {
    output: oneshot::Sender<Result<DataResult, SharedWriteError>>,
    slot: OwnedSemaphorePermit,
    writer: OwnedSemaphorePermit,
}

impl WriteRequest {
    fn finish(self, result: Result<DataResult, SharedWriteError>) {
        drop(self.slot);
        drop(self.writer);
        let _ = self.output.send(result);
    }
}

enum Event {
    Header(Vec<DataColumn>, usize),
    Row(Vec<DataValue>, usize),
    Terminal(Result<DataStats, SharedReadError>),
}

fn allocate_id(ids: &AtomicU64) -> Result<u64, ConnectionError> {
    let last = ids
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
            next_request_id(id).ok()
        })
        .map_err(|_| ConnectionError::RequestIdsExhausted)?;
    next_request_id(last)
}

impl Connection {
    /// Hand this bridge over to a cloneable interface for independent reads.
    ///
    /// This consumes the serial connection after its pending cleanup.
    /// A preview.27 or later bridge supports dynamic parallel read admission.
    /// Every read has its own snapshot, request ID and credit window.
    /// Preview.29 and later also support standalone writes on this interface.
    pub async fn into_shared_reads(mut self) -> Result<SharedReadConnection, ConnectionError> {
        let codec = self.data_codec()?;
        self.await_cleanup(None).await?;
        let capacity = self.parallel_query_batch_limit();
        let limit = self.hello.frame_limit;
        let process = self
            .process
            .take()
            .ok_or(ConnectionError::TransportClosed)?;
        let runtime = process.runtime.clone();
        let transport = Transport::start(process, limit, capacity)?;
        let ids = Arc::new(AtomicU64::new(self.last_request));
        let cancelled = Arc::new(Notify::new());
        let (commands, inbox) = mpsc::channel(capacity);
        let (stop, stop_signal) = watch::channel(false);
        let (report, done) = watch::channel(None);
        let config = DriverConfig {
            codec,
            limit,
            close_timeout: self.close_timeout,
            ids: Arc::clone(&ids),
            cancelled: Arc::clone(&cancelled),
        };
        runtime.spawn(async move {
            let result = driver::run(transport, inbox, stop_signal, config).await;
            report.send_replace(Some(result));
        });
        Ok(SharedReadConnection {
            session: Arc::new(Session {
                hello: self.hello.clone(),
                ids,
                slots: Arc::new(Semaphore::new(capacity)),
                writer: Arc::new(Semaphore::new(1)),
                status_slot: Arc::new(Semaphore::new(1)),
                capacity,
                commands,
                cancelled,
                stop,
                done,
            }),
        })
    }
}

impl SharedReadConnection {
    /// Metadata from the verified bridge handshake.
    pub fn negotiated(&self) -> &AcceptedHello {
        &self.session.hello
    }

    /// Client admission limit from the negotiated frame and credit sizes.
    ///
    /// A slot stays reserved until the driver drains the wire replies and
    /// the task observes the terminal result or drops its stream.
    pub fn capacity(&self) -> usize {
        self.session.capacity
    }

    /// Open an independent query with inline parameters and rows.
    ///
    /// The bridge may apply a tighter resource limit. A rejected request
    /// leaves other reads active. Dropping the open future cancels that
    /// request if it has reached the bridge.
    pub async fn query(
        &self,
        text: &str,
        params: &DataParams,
    ) -> Result<SharedQueryStream, SharedReadError> {
        self.query_with_deadline(text, params, None).await
    }

    /// Open a shared read with an absolute deadline for its column header.
    ///
    /// Expiry before dispatch leaves the query unsent. If the header is
    /// late after dispatch, the SDK cancels and drains this request while
    /// other queries continue. It returns `QueryDeadlineElapsed` after
    /// confirmed cancellation or completion, and preserves other errors.
    /// Use the same deadline with [SharedQueryStream::next_row_until]
    /// to apply it to row consumption as well.
    pub async fn query_until(
        &self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<SharedQueryStream, SharedReadError> {
        self.query_with_deadline(text, params, Some(deadline)).await
    }

    async fn query_with_deadline(
        &self,
        text: &str,
        params: &DataParams,
        deadline: Option<Instant>,
    ) -> Result<SharedQueryStream, SharedReadError> {
        if super::deadline_elapsed(deadline) {
            return Err(ConnectionError::QueryDeadlineElapsed.into());
        }
        let session = &self.session;
        if *session.stop.borrow() || session.commands.is_closed() {
            return Err(ConnectionError::TransportClosed.into());
        }
        let permit = Arc::new(
            Arc::clone(&session.slots)
                .try_acquire_owned()
                .map_err(|_| SharedReadError::AtCapacity {
                    limit: session.capacity,
                })?,
        );
        let id = allocate_id(&session.ids)?;
        let frame = encode_parallel_read(
            session.hello.codec,
            &id.to_string(),
            text,
            params,
            session.hello.frame_limit,
            &session.hello.value_limits,
        )?;
        let (output, inbox) = mpsc::channel(2);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut stream = SharedQueryStream {
            session: Arc::clone(session),
            id,
            cancel: Arc::clone(&cancel),
            permit: Some(Arc::clone(&permit)),
            inbox,
            columns: None,
            credit: None,
            end: None,
        };
        let queue = session.commands.send(Command::Open {
            id,
            frame,
            output,
            permit,
            cancel,
            deadline,
        });
        match deadline {
            Some(deadline) => timeout_at(deadline, queue)
                .await
                .map_err(|_| ConnectionError::QueryDeadlineElapsed)?,
            None => queue.await,
        }
        .map_err(|_| ConnectionError::TransportClosed)?;
        let event = match deadline {
            Some(deadline) => timeout_at(deadline, stream.receive())
                .await
                .ok()
                .transpose()?,
            None => Some(stream.receive().await?),
        };
        match event {
            Some(Event::Header(columns, bytes)) => {
                stream.columns = Some(columns);
                stream.credit = Some(bytes);
                if !super::deadline_elapsed(deadline) {
                    return Ok(stream);
                }
            }
            Some(Event::Terminal(result)) => {
                stream.terminal(result)?;
                return Err(ConnectionError::InvalidDataReply(
                    "shared read ended before its header",
                )
                .into());
            }
            Some(Event::Row(_, _)) => {
                return Err(ConnectionError::InvalidDataReply("shared row before header").into());
            }
            None => {}
        }
        stream.cancel().await?;
        Err(ConnectionError::QueryDeadlineElapsed.into())
    }

    /// Run one standalone write alongside independent reads.
    ///
    /// This requires a preview.29 or later bridge. Parameters and result
    /// rows each fit an inline frame. A write shares the connection's
    /// admission budget and writer slot until its terminal response.
    ///
    /// A result that created a commit carries its receipt. A bridge error may
    /// carry a receipt or a pending token, and `COMMIT_UNKNOWN` means the
    /// outcome needs to be reconciled before retry. The SDK drains the
    /// terminal even when the result exceeds the materialization limit.
    ///
    /// Once the request has been queued, dropping the future forfeits the
    /// result. The driver processes the write to its terminal reply while
    /// the session remains open. Closing first can leave the outcome unknown.
    pub async fn exec_parallel(
        &self,
        text: &str,
        params: &DataParams,
    ) -> Result<DataResult, SharedWriteError> {
        self.exec_with_deadline(text, params, None).await
    }

    /// Run a standalone shared write with an absolute Tokio deadline.
    ///
    /// A deadline reached before dispatch returns
    /// `NotSent(ExecDeadlineElapsed)`. After dispatch, the driver requests
    /// cancellation of this write and waits for the terminal response and
    /// cancellation acknowledgement within the connection's cleanup budget.
    ///
    /// The terminal result controls the outcome. A canceled write can
    /// already have a durable receipt or pending token. If cancellation
    /// cleanup fails, the session closes and the SDK preserves any terminal
    /// result it validated. If the terminal was lost it returns
    /// [SharedWriteError::OutcomeUnknown].
    pub async fn exec_parallel_until(
        &self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<DataResult, SharedWriteError> {
        self.exec_with_deadline(text, params, Some(deadline)).await
    }

    async fn exec_with_deadline(
        &self,
        text: &str,
        params: &DataParams,
        deadline: Option<Instant>,
    ) -> Result<DataResult, SharedWriteError> {
        if super::deadline_elapsed(deadline) {
            return Err(ConnectionError::ExecDeadlineElapsed.into());
        }
        let session = &self.session;
        if *session.stop.borrow() || session.commands.is_closed() {
            return Err(ConnectionError::TransportClosed.into());
        }
        let writer = Arc::clone(&session.writer)
            .try_acquire_owned()
            .map_err(|_| SharedWriteError::WriteInProgress)?;
        let slot = Arc::clone(&session.slots)
            .try_acquire_owned()
            .map_err(|_| SharedWriteError::AtCapacity {
                limit: session.capacity,
            })?;
        let id = allocate_id(&session.ids)?;
        let frame = encode_parallel_operation(
            session.hello.codec,
            &id.to_string(),
            Kind::ExecParallel,
            text,
            params,
            session.hello.frame_limit,
            &session.hello.value_limits,
        )?;
        let (output, result) = oneshot::channel();
        let submitted = Arc::new(AtomicBool::new(false));
        let queue = session.commands.send(Command::Exec {
            id,
            frame,
            request: WriteRequest {
                output,
                slot,
                writer,
            },
            submitted: Arc::clone(&submitted),
            deadline,
        });
        match deadline {
            Some(deadline) => timeout_at(deadline, queue)
                .await
                .map_err(|_| ConnectionError::ExecDeadlineElapsed)?,
            None => queue.await,
        }
        .map_err(|_| ConnectionError::TransportClosed)?;
        result.await.unwrap_or_else(|_| {
            Err(if submitted.load(Ordering::Acquire) {
                SharedWriteError::OutcomeUnknown(Arc::new(ConnectionError::TransportClosed))
            } else {
                ConnectionError::TransportClosed.into()
            })
        })
    }

    /// Ask this bridge about an observed commit token while streams are open.
    ///
    /// The lookup uses its own slot and needs no data credit. Calls queue
    /// behind a previously admitted lookup.
    pub async fn commit_status(&self, token: CommitToken) -> Result<CommitState, SharedReadError> {
        let session = &self.session;
        let permit = Arc::clone(&session.status_slot)
            .acquire_owned()
            .await
            .map_err(|_| ConnectionError::TransportClosed)?;
        if *session.stop.borrow() || session.commands.is_closed() {
            return Err(ConnectionError::TransportClosed.into());
        }
        let id = allocate_id(&session.ids)?;
        let frame = control::encode(
            session.hello.codec,
            &id.to_string(),
            Request::CommitStatus(token),
        );
        let (output, result) = oneshot::channel();
        session
            .commands
            .send(Command::CommitStatus {
                id,
                frame,
                output,
                permit,
            })
            .await
            .map_err(|_| ConnectionError::TransportClosed)?;
        result.await.map_err(|_| ConnectionError::TransportClosed)?
    }

    /// Cancel all live reads and close the shared session.
    ///
    /// This closes the session for every clone and stream. An orderly
    /// shutdown closes stdin and waits for the bridge within the original
    /// connection's close timeout. A write without a terminal reply may
    /// return [SharedWriteError::OutcomeUnknown]. A transport failure returns its error
    /// while shutdown and reaping proceed in the background.
    pub async fn close(&self) -> Result<(), SharedReadError> {
        self.session.stop.send_replace(true);
        let mut done = self.session.done.clone();
        loop {
            let outcome = done.borrow_and_update().clone();
            if let Some(result) = outcome {
                return result.map_err(SharedReadError::Transport);
            }
            done.changed()
                .await
                .map_err(|_| ConnectionError::TransportClosed)?;
        }
    }
}

/// One owned query stream. Move it to the Tokio task consuming its rows.
///
/// A dropped row future keeps any outstanding credit and its row in the
/// stream. Dropping the stream itself requests cancellation of its query.
#[must_use = "read, finish or cancel the shared query stream"]
pub struct SharedQueryStream {
    session: Arc<Session>,
    id: u64,
    cancel: Arc<AtomicBool>,
    permit: Option<Arc<OwnedSemaphorePermit>>,
    inbox: mpsc::Receiver<Event>,
    columns: Option<Vec<DataColumn>>,
    credit: Option<usize>,
    end: Option<End>,
}

enum End {
    Complete(DataStats),
    Canceled,
    Failed,
}

impl SharedQueryStream {
    /// Column metadata received when this stream opened.
    pub fn columns(&self) -> &[DataColumn] {
        self.columns.as_deref().unwrap_or(&[])
    }

    /// Advance this read and return its next row.
    ///
    /// Dropping this future between calls is safe. A later call can collect
    /// any row already granted credit.
    pub async fn next_row(&mut self) -> Result<Option<Vec<DataValue>>, SharedReadError> {
        match &self.end {
            Some(End::Complete(_)) => return Ok(None),
            Some(_) => return Err(ConnectionError::QueryStreamFailed.into()),
            None => {}
        }
        if !self.cancel.load(Ordering::Acquire)
            && let Some(bytes) = self.credit
        {
            // After a transport failure the mailbox can still contain the
            // actual terminal error, even if the command queue is closed.
            let _ = self
                .session
                .commands
                .send(Command::Credit { id: self.id, bytes })
                .await;
            self.credit = None;
        }
        loop {
            match self.receive().await? {
                Event::Row(row, bytes) if !self.cancel.load(Ordering::Acquire) => {
                    self.credit = Some(bytes);
                    return Ok(Some(row));
                }
                Event::Row(_, _) => {}
                Event::Terminal(result) => return self.terminal(result).map(|()| None),
                Event::Header(_, _) => {
                    return Err(
                        ConnectionError::InvalidDataReply("duplicate shared read header").into(),
                    );
                }
            }
        }
    }

    /// Advance this read with an absolute deadline.
    ///
    /// Expiry cancels this query. The return can extend past the deadline
    /// while the driver waits for cancellation to finish.
    pub async fn next_row_until(
        &mut self,
        deadline: Instant,
    ) -> Result<Option<Vec<DataValue>>, SharedReadError> {
        if Instant::now() < deadline
            && let Ok(result) = timeout_at(deadline, self.next_row()).await
        {
            let row = result?;
            if row.is_none() || Instant::now() < deadline {
                return Ok(row);
            }
        }
        match self.cancel().await? {
            QueryCancellation::Canceled => Err(ConnectionError::QueryDeadlineElapsed.into()),
            QueryCancellation::Completed(_) => Ok(None),
        }
    }

    /// Drain this stream and return its terminal statistics.
    pub async fn finish(&mut self) -> Result<DataStats, SharedReadError> {
        while self.next_row().await?.is_some() {}
        let Some(End::Complete(stats)) = &self.end else {
            return Err(ConnectionError::QueryStreamFailed.into());
        };
        Ok(stats.clone())
    }

    /// Request cancellation and wait for the driver to drain its replies.
    pub async fn cancel(&mut self) -> Result<QueryCancellation, SharedReadError> {
        self.request_cancel();
        while self.end.is_none() {
            match self.receive().await? {
                Event::Row(_, _) => {}
                Event::Terminal(result) => {
                    let result = self.terminal(result);
                    if !matches!(self.end, Some(End::Canceled)) {
                        result?;
                    }
                }
                Event::Header(columns, _) if self.columns.is_none() => {
                    // A header can already be in the inbox when an open
                    // deadline fires. Keep its columns for a typed error.
                    self.columns = Some(columns);
                }
                Event::Header(_, _) => {
                    return Err(
                        ConnectionError::InvalidDataReply("duplicate shared read header").into(),
                    );
                }
            }
        }
        match &self.end {
            Some(End::Complete(stats)) => Ok(QueryCancellation::Completed(stats.clone())),
            Some(End::Canceled) => Ok(QueryCancellation::Canceled),
            _ => Err(ConnectionError::QueryStreamFailed.into()),
        }
    }

    fn request_cancel(&self) {
        if self.end.is_none() && !self.cancel.swap(true, Ordering::AcqRel) {
            self.session.cancelled.notify_one();
        }
    }

    async fn receive(&mut self) -> Result<Event, SharedReadError> {
        if let Some(event) = self.inbox.recv().await {
            return Ok(event);
        }
        self.end = Some(End::Failed);
        self.permit = None;
        Err(ConnectionError::TransportClosed.into())
    }

    fn terminal(
        &mut self,
        result: Result<DataStats, SharedReadError>,
    ) -> Result<(), SharedReadError> {
        self.credit = None;
        self.permit = None;
        match result {
            Ok(stats) => {
                self.end = Some(End::Complete(stats));
                Ok(())
            }
            Err(mut error) => {
                let canceled =
                    if let SharedReadError::Connection(ConnectionError::DataRequest(request)) =
                        &mut error
                    {
                        request.columns.clone_from(&self.columns);
                        request.failure.code == "CANCELED"
                    } else {
                        false
                    };
                self.end = Some(if canceled { End::Canceled } else { End::Failed });
                Err(error)
            }
        }
    }
}

impl Drop for SharedQueryStream {
    fn drop(&mut self) {
        self.request_cancel();
    }
}
