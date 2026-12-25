use thiserror::Error;

use super::{
    CancelReply, Codec, Connection, ConnectionError, DataColumn, DataExchange, DataParams,
    DataRequestError, DataRequestId, DataStats, DataValue, Instant, Process, QueryCancellation,
    StreamFrame, StreamFrames, accept_data_reply, deadline_elapsed, encode_parallel_read,
    next_request_id, send_data_cancel,
};
use super::{CleanupAction, MAX_FRAME_LIMIT, control, data};

const CONNECTION_CREDIT_BYTES: usize = 8 << 20;
const MAX_PARALLEL_READS: usize = 128;

/// An invalid batch argument or an error from its connection.
#[derive(Debug, Error)]
pub enum ParallelQueryError {
    /// The batch must be nonempty and fit the connection's credit budget.
    #[error("parallel query batch contains {requested} reads, expected 1 through {maximum}")]
    InvalidCount { requested: usize, maximum: usize },
    /// The selected zero-based read is outside the batch.
    #[error("parallel read index {index} is outside the batch of {count} reads")]
    InvalidIndex { index: usize, count: usize },
    /// The underlying query or transport failed.
    #[error(transparent)]
    Connection(#[from] ConnectionError),
}

/// Selects one of the two reads in [ParallelQueryStreams].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParallelRead {
    First,
    Second,
}

impl ParallelRead {
    const fn index(self) -> usize {
        match self {
            Self::First => 0,
            Self::Second => 1,
        }
    }
}

/// Two independent query streams borrowing one connection.
///
/// Choose a stream for each read, finish or cancellation call. The other
/// stream keeps its pending credit and can be read later. A scoped failure
/// is associated with its own stream. Invalid framing or an interrupted
/// exchange starts EOF shutdown for the pair.
#[must_use = "read, finish or cancel each query stream"]
pub struct ParallelQueryStreams<'a>(ParallelQueryBatch<'a>);

/// A batch of independent inline query streams borrowing one connection.
///
/// Select reads by their zero-based index in the input batch. The other
/// reads retain their own credit and snapshots. An operation error is scoped
/// to its read. Dropping the batch cancels its remaining reads before the
/// connection is reused.
#[must_use = "read, finish or cancel the query batch"]
pub struct ParallelQueryBatch<'a> {
    connection: &'a mut Connection,
    columns: Vec<Vec<DataColumn>>,
    slots: Option<ParallelSlots>,
}

impl Connection {
    /// Open two independent read streams on a preview.24 or later bridge.
    ///
    /// Each tuple supplies the query and inline parameters. Both reads use
    /// their own snapshot. A complete startup error from either query is
    /// returned to the caller. Any sibling still running is canceled before
    /// another operation can use the connection.
    pub async fn query_parallel_streams(
        &mut self,
        first: (&str, &DataParams),
        second: (&str, &DataParams),
    ) -> Result<ParallelQueryStreams<'_>, ConnectionError> {
        self.open_parallel_reads(&[first, second])
            .await
            .map(ParallelQueryStreams)
    }

    /// Maximum batch size allowed by the negotiated frame size and credit budget.
    ///
    /// The bridge can refuse an otherwise valid batch because of remaining
    /// engine resources or a lower limit on earlier previews.
    pub fn parallel_query_batch_limit(&self) -> usize {
        (CONNECTION_CREDIT_BYTES / self.hello.frame_limit as usize).min(MAX_PARALLEL_READS)
    }

    /// Open a batch of independent read streams.
    ///
    /// Each query uses inline parameters and returns inline rows. All queries
    /// are encoded before any query is sent. If a query is refused during
    /// startup, the SDK cancels the reads that opened before it, preserving
    /// the connection after cleanup. A preview.24–.26 bridge admits up to two
    /// simultaneous reads.
    pub async fn query_parallel_batch(
        &mut self,
        reads: &[(&str, &DataParams)],
    ) -> Result<ParallelQueryBatch<'_>, ParallelQueryError> {
        let maximum = self.parallel_query_batch_limit();
        if reads.is_empty() || reads.len() > maximum {
            return Err(ParallelQueryError::InvalidCount {
                requested: reads.len(),
                maximum,
            });
        }
        self.open_parallel_reads(reads).await.map_err(Into::into)
    }

    async fn open_parallel_reads(
        &mut self,
        reads: &[(&str, &DataParams)],
    ) -> Result<ParallelQueryBatch<'_>, ConnectionError> {
        let codec = self.data_codec()?;
        self.await_cleanup(None).await?;

        let mut requests = Vec::with_capacity(reads.len());
        let mut target = self.last_request;
        let limit = self.hello.frame_limit;
        let limits = &self.hello.value_limits;
        for &(text, params) in reads {
            target = next_request_id(target)?;
            let request = DataRequestId::new(target);
            let frame =
                encode_parallel_read(codec, &request.request_id, text, params, limit, limits)?;
            requests.push((request, frame));
        }

        let mut slots = ParallelSlots(Vec::with_capacity(reads.len()));
        let mut columns = Vec::with_capacity(reads.len());
        let mut exchange = self.new_data_exchange(requests[0].0.target)?;
        for (read, (request, frame)) in requests.into_iter().enumerate() {
            *exchange.last_request = request.target;
            exchange.send(frame).await?;
            slots.0.push(Lane {
                request,
                frames: StreamFrames::default(),
                state: LaneState::Opening,
            });

            // Wait for the header before opening the next read. With its
            // header credit held here, the previous read can only conclude.
            let (reader, event) = ParallelReader::new(slots, read, Receive::Header)
                .receive_selected(&mut exchange, None)
                .await?;
            slots = reader.slots;
            match event {
                Event::Header(header) => columns.push(header),
                Event::Terminal(_) => {
                    let error = slots.lane_mut(read).terminal_error(None);
                    exchange.complete();
                    drop(exchange);
                    schedule_cleanup(self, slots);
                    return Err(error);
                }
                _ => unreachable!("header reader accepts a header or terminal"),
            }
        }
        exchange.complete();
        drop(exchange);
        Ok(ParallelQueryBatch {
            connection: self,
            columns,
            slots: Some(slots),
        })
    }
}

impl ParallelQueryStreams<'_> {
    /// Return the selected stream's column metadata.
    pub fn columns(&self, read: ParallelRead) -> &[DataColumn] {
        &self.0.columns[read.index()]
    }

    /// Return the next row of the selected stream.
    pub async fn next_row(
        &mut self,
        read: ParallelRead,
    ) -> Result<Option<Vec<DataValue>>, ConnectionError> {
        self.0.read_row(read.index(), None).await
    }

    /// Read one row with an absolute deadline for the selected stream.
    ///
    /// Expiry requests cancellation for that stream and drains its replies.
    /// Cleanup can extend past the deadline. A query that already completed
    /// keeps its terminal statistics.
    pub async fn next_row_until(
        &mut self,
        read: ParallelRead,
        deadline: Instant,
    ) -> Result<Option<Vec<DataValue>>, ConnectionError> {
        self.0.read_row(read.index(), Some(deadline)).await
    }

    /// Drain the selected stream and return its terminal statistics.
    pub async fn finish(&mut self, read: ParallelRead) -> Result<DataStats, ConnectionError> {
        self.0.finish_read(read.index()).await
    }

    /// Cancel the selected stream and wait for its acknowledgement and terminal reply.
    pub async fn cancel(
        &mut self,
        read: ParallelRead,
    ) -> Result<QueryCancellation, ConnectionError> {
        self.0.cancel_read(read.index()).await
    }
}

impl ParallelQueryBatch<'_> {
    /// Number of reads in the batch, including reads that have concluded.
    pub fn len(&self) -> usize {
        self.columns.len()
    }

    /// Whether the batch contains no reads. A successfully opened batch is nonempty.
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// Return the selected stream's column metadata.
    pub fn columns(&self, read: usize) -> Result<&[DataColumn], ParallelQueryError> {
        self.check_index(read)?;
        Ok(&self.columns[read])
    }

    /// Return the next row of the selected stream.
    pub async fn next_row(
        &mut self,
        read: usize,
    ) -> Result<Option<Vec<DataValue>>, ParallelQueryError> {
        self.check_index(read)?;
        self.read_row(read, None).await.map_err(Into::into)
    }

    /// Read one row with an absolute deadline for the selected stream.
    ///
    /// Expiry requests cancellation and drains that read's replies. Cleanup
    /// can extend past the deadline. A query that already completed keeps its
    /// terminal statistics.
    pub async fn next_row_until(
        &mut self,
        read: usize,
        deadline: Instant,
    ) -> Result<Option<Vec<DataValue>>, ParallelQueryError> {
        self.check_index(read)?;
        self.read_row(read, Some(deadline))
            .await
            .map_err(Into::into)
    }

    fn check_index(&self, read: usize) -> Result<(), ParallelQueryError> {
        if read >= self.len() {
            return Err(ParallelQueryError::InvalidIndex {
                index: read,
                count: self.len(),
            });
        }
        Ok(())
    }

    async fn read_row(
        &mut self,
        read: usize,
        deadline: Option<Instant>,
    ) -> Result<Option<Vec<DataValue>>, ConnectionError> {
        let columns = &self.columns[read];
        let slots = self
            .slots
            .as_mut()
            .ok_or(ConnectionError::TransportClosed)?;
        let Some(credit) = slots.lane_mut(read).pending_credit(columns)? else {
            return Ok(None);
        };
        let request = slots.lane(read).request.clone();
        let slots = self.slots.take().expect("parallel slots are present");
        let mut exchange = self.connection.resume_data_exchange(request)?;
        let (mut slots, outcome) = next_lane(&mut exchange, slots, read, credit, deadline).await?;
        let lane = slots.lane_mut(read);
        let result = match outcome {
            ReadOutcome::Row(row) => Ok(Some(row)),
            ReadOutcome::Terminal => lane.pending_credit(columns).map(|_| None),
            ReadOutcome::Deadline => match lane.cancellation(columns) {
                Ok(QueryCancellation::Canceled) => Err(ConnectionError::QueryDeadlineElapsed),
                Ok(QueryCancellation::Completed(_)) => Ok(None),
                Err(error) => Err(error),
            },
        };
        exchange.complete();
        self.slots = Some(slots);
        result
    }

    /// Drain the selected stream and return its terminal statistics.
    pub async fn finish(&mut self, read: usize) -> Result<DataStats, ParallelQueryError> {
        self.check_index(read)?;
        self.finish_read(read).await.map_err(Into::into)
    }

    async fn finish_read(&mut self, read: usize) -> Result<DataStats, ConnectionError> {
        while self.read_row(read, None).await?.is_some() {}
        let slots = self
            .slots
            .as_ref()
            .ok_or(ConnectionError::TransportClosed)?;
        match &slots.lane(read).state {
            LaneState::Complete(stats) => Ok(stats.clone()),
            _ => unreachable!("next_row returns None only on successful completion"),
        }
    }

    /// Cancel the selected stream and wait for its acknowledgement and terminal reply.
    pub async fn cancel(&mut self, read: usize) -> Result<QueryCancellation, ParallelQueryError> {
        self.check_index(read)?;
        self.cancel_read(read).await.map_err(Into::into)
    }

    async fn cancel_read(&mut self, read: usize) -> Result<QueryCancellation, ConnectionError> {
        let columns = &self.columns[read];
        let slots = self
            .slots
            .as_mut()
            .ok_or(ConnectionError::TransportClosed)?;
        if !slots.lane(read).live() {
            return slots.lane_mut(read).cancellation(columns);
        }
        let request = slots.lane(read).request.clone();
        let slots = self.slots.take().expect("parallel slots are present");
        let mut exchange = self.connection.resume_data_exchange(request)?;
        let mut slots = cancel_lane(&mut exchange, slots, read).await?;
        let result = slots.lane_mut(read).cancellation(columns);
        exchange.complete();
        self.slots = Some(slots);
        result
    }
}

impl Drop for ParallelQueryBatch<'_> {
    fn drop(&mut self) {
        if let Some(slots) = self.slots.take() {
            schedule_cleanup(self.connection, slots);
        }
    }
}

fn schedule_cleanup(connection: &mut Connection, slots: ParallelSlots) {
    if slots.0.iter().any(Lane::live) {
        connection.cleanup_on_drop(CleanupAction::CancelParallelReads(slots));
    }
}

pub(super) struct ParallelSlots(Vec<Lane>);

impl ParallelSlots {
    fn lane(&self, read: usize) -> &Lane {
        &self.0[read]
    }

    fn lane_mut(&mut self, read: usize) -> &mut Lane {
        &mut self.0[read]
    }
}

struct Lane {
    request: DataRequestId,
    frames: StreamFrames,
    state: LaneState,
}

enum LaneState {
    Opening,
    Paused(usize),
    Complete(DataStats),
    Failed(Option<Box<DataRequestError>>),
}

impl Lane {
    fn live(&self) -> bool {
        matches!(self.state, LaneState::Opening | LaneState::Paused(_))
    }

    fn pending_credit(&mut self, columns: &[DataColumn]) -> Result<Option<usize>, ConnectionError> {
        match self.state {
            LaneState::Paused(bytes) => Ok(Some(bytes)),
            LaneState::Complete(_) => Ok(None),
            LaneState::Failed(_) => Err(self.terminal_error(Some(columns))),
            LaneState::Opening => Err(data::invalid("parallel stream has no header")),
        }
    }

    fn terminal_error(&mut self, columns: Option<&[DataColumn]>) -> ConnectionError {
        if let LaneState::Failed(error) = &mut self.state
            && let Some(mut error) = error.take()
        {
            error.columns = columns.map(<[_]>::to_vec);
            return ConnectionError::DataRequest(error);
        }
        ConnectionError::QueryStreamFailed
    }

    fn cancellation(
        &mut self,
        columns: &[DataColumn],
    ) -> Result<QueryCancellation, ConnectionError> {
        if let LaneState::Complete(stats) = &self.state {
            return Ok(QueryCancellation::Completed(stats.clone()));
        }
        match self.terminal_error(Some(columns)) {
            ConnectionError::DataRequest(error) if error.failure.code == "CANCELED" => {
                Ok(QueryCancellation::Canceled)
            }
            error => Err(error),
        }
    }

    fn decode(
        &mut self,
        codec: Codec,
        envelope: control::Envelope<'_>,
    ) -> Result<StreamFrame, ConnectionError> {
        self.frames
            .accept_envelope(codec, envelope, &self.request.request_id)
    }
}

enum Receive {
    Header,
    Row,
    Cancel { ack: CancelReply, pending_row: bool },
}

enum Event {
    Header(Vec<DataColumn>),
    Row(Vec<DataValue>),
    Terminal(usize),
    Ack,
}

struct ParallelReader {
    slots: ParallelSlots,
    selected: usize,
    mode: Receive,
}

impl ParallelReader {
    fn new(slots: ParallelSlots, selected: usize, mode: Receive) -> Self {
        Self {
            slots,
            selected,
            mode,
        }
    }

    fn accept(&mut self, codec: Codec, reply: &[u8]) -> Result<Event, ConnectionError> {
        let envelope = data::decode_envelope(codec, reply)?;
        if let Receive::Cancel { ack, .. } = &mut self.mode
            && envelope.id == ack.id.as_bytes()
        {
            ack.accept_ack(codec, reply)?;
            return Ok(Event::Ack);
        }
        if envelope.id.is_empty() && envelope.kind == b"error" {
            let StreamFrame::Fatal(error) =
                self.slots.lane_mut(self.selected).decode(codec, envelope)?
            else {
                return Err(data::invalid("expected a connection error"));
            };
            return Err(ConnectionError::FatalRequest(error));
        }

        let read = self
            .slots
            .0
            .iter()
            .position(|lane| envelope.id == lane.request.request_id.as_bytes())
            .ok_or_else(|| data::invalid("unexpected response ID for parallel streams"))?;
        if !self.slots.lane(read).live() {
            return Err(data::invalid("response after parallel stream completion"));
        }
        // Other streams retain their credit and can only send terminals.
        let allowed = matches!(envelope.kind, b"end" | b"error")
            || (read == self.selected && self.allow_data(envelope.kind));
        if !allowed {
            return Err(data::invalid("unexpected frame for parallel stream"));
        }
        let lane = self.slots.lane_mut(read);
        let terminal = match lane.decode(codec, envelope)? {
            StreamFrame::Header(columns) => {
                lane.state = LaneState::Paused(reply.len());
                return Ok(Event::Header(columns));
            }
            StreamFrame::Row(row) => {
                lane.state = LaneState::Paused(reply.len());
                return Ok(Event::Row(row));
            }
            StreamFrame::End(stats) => LaneState::Complete(stats),
            StreamFrame::Error(error) => LaneState::Failed(Some(error)),
            _ => return Err(data::invalid("invalid inline parallel stream frame")),
        };
        lane.state = terminal;
        Ok(Event::Terminal(read))
    }

    async fn receive_selected(
        mut self,
        exchange: &mut DataExchange<'_>,
        deadline: Option<Instant>,
    ) -> Result<(Self, Event), ConnectionError> {
        let codec = exchange.codec;
        loop {
            let reply = if let (Receive::Row, Some(at)) = (&self.mode, deadline) {
                let (reply, cancel) = exchange.receive_until(at, MAX_FRAME_LIMIT).await?;
                if let Some(id) = cancel {
                    self.mode = Receive::Cancel {
                        ack: CancelReply::new(id),
                        pending_row: true,
                    };
                }
                reply
            } else {
                exchange.receive_reply(MAX_FRAME_LIMIT).await?
            };
            let (next, event) = accept_data_reply(
                &exchange.guard.process.runtime,
                self,
                move |reader, reply, _| reader.accept(codec, reply),
                reply,
                &exchange.request_id,
            )
            .await?;
            self = next;
            if !matches!(event, Event::Terminal(read) if read != self.selected) {
                return Ok((self, event));
            }
        }
    }

    fn canceled(&self) -> bool {
        matches!(&self.mode, Receive::Cancel { ack, .. } if ack.acknowledged)
            && !self.slots.lane(self.selected).live()
    }

    fn allow_data(&mut self, kind: &[u8]) -> bool {
        match (&mut self.mode, kind) {
            (Receive::Header, b"header") | (Receive::Row, b"rows") => true,
            (Receive::Cancel { pending_row, .. }, b"rows") => {
                // A deadline after returning credit can race with one row.
                std::mem::take(pending_row)
            }
            _ => false,
        }
    }

    async fn drain_cancel(
        mut self,
        exchange: &mut DataExchange<'_>,
    ) -> Result<ParallelSlots, ConnectionError> {
        while !self.canceled() {
            (self, _) = self.receive_selected(exchange, None).await?;
        }
        Ok(self.slots)
    }
}

enum ReadOutcome {
    Row(Vec<DataValue>),
    Terminal,
    Deadline,
}

async fn next_lane(
    exchange: &mut DataExchange<'_>,
    slots: ParallelSlots,
    read: usize,
    credit: usize,
    deadline: Option<Instant>,
) -> Result<(ParallelSlots, ReadOutcome), ConnectionError> {
    if deadline_elapsed(deadline) {
        let slots = cancel_lane(exchange, slots, read).await?;
        return Ok((slots, ReadOutcome::Deadline));
    }
    exchange.refund(credit).await?;
    let (reader, event) = ParallelReader::new(slots, read, Receive::Row)
        .receive_selected(exchange, deadline)
        .await?;
    if matches!(reader.mode, Receive::Cancel { .. }) {
        return Ok((reader.drain_cancel(exchange).await?, ReadOutcome::Deadline));
    }
    match event {
        Event::Row(_) if deadline_elapsed(deadline) => {
            let slots = cancel_lane(exchange, reader.slots, read).await?;
            Ok((slots, ReadOutcome::Deadline))
        }
        Event::Row(row) => Ok((reader.slots, ReadOutcome::Row(row))),
        Event::Terminal(_) => Ok((reader.slots, ReadOutcome::Terminal)),
        _ => unreachable!("row reader accepts a row or terminal"),
    }
}

async fn cancel_lane(
    exchange: &mut DataExchange<'_>,
    slots: ParallelSlots,
    read: usize,
) -> Result<ParallelSlots, ConnectionError> {
    let cancel = send_data_cancel(
        &mut exchange.guard.process.stdin,
        exchange.last_request,
        exchange.codec,
        &slots.lane(read).request.request_id,
        exchange.limit,
    )
    .await?;
    ParallelReader::new(
        slots,
        read,
        Receive::Cancel {
            ack: CancelReply::new(cancel),
            pending_row: false,
        },
    )
    .drain_cancel(exchange)
    .await
}

pub(super) async fn cancel_remaining(
    process: &mut Process,
    last_request: &mut u64,
    codec: Codec,
    limit: u32,
    mut slots: ParallelSlots,
) -> Result<(), ConnectionError> {
    let first = slots.lane(0).request.clone();
    let mut exchange = DataExchange::new(process, last_request, first, limit, codec);
    for read in 0..slots.0.len() {
        if slots.lane(read).live() {
            slots = cancel_lane(&mut exchange, slots, read).await?;
        }
    }
    exchange.complete();
    Ok(())
}
