use std::io;
use std::path::Path;
use std::pin::pin;
use std::process::ExitStatus;
use std::time::Duration;

use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::{JoinError, JoinHandle};
use tokio::time::{Instant, timeout, timeout_at};

#[cfg(any(unix, windows))]
use tokio::process::Child;

use crate::control::{self, CommitState, CommitToken, Completion, Request, RequestError};
use crate::data::{
    self, DataColumn, DataParams, DataRequestError, DataResult, DataStats, Kind, Reply,
    ResultFrames, StreamFrame, StreamFrames,
};
use crate::data_value::DataValue;
use crate::framing::{FrameError, MAX_FRAME_LIMIT, read_frame_at_most, write_frame};
use crate::g2_request;
use crate::hello::{AcceptedHello, Codec, HelloError, HelloOffer, StartupRejection, ValueLimits};
use crate::highlight::{self, HighlightOptions, HighlightResult};
use crate::launch::{LaunchError, LaunchOptions};
use crate::maintenance::{
    self, BackupSummary, CheckLevel, CheckOptions, CheckReport, ExportOptions, ExportReport,
};
use crate::param_fragments::ParamUpload;
use crate::search::{self, TextSearchOptions, TextSearchResult};
use crate::transaction_wire::{
    self, Request as TransactionRequest, Success as TransactionSuccess, TransactionMode,
    TransactionReceipt, TransactionRequestError,
};

#[cfg(any(unix, windows))]
use crate::hello::{HelloOutcome, exchange_hello};
#[cfg(any(unix, windows))]
use crate::launch::launch;

mod parallel;
pub use parallel::{ParallelQueryBatch, ParallelQueryError, ParallelQueryStreams, ParallelRead};
mod shared;
pub use shared::{SharedQueryStream, SharedReadConnection, SharedReadError, SharedWriteError};

#[path = "ankd.rs"]
pub(crate) mod ankd;

const BLOCKING_DATA_DECODE_BYTES: usize = 64 << 10;

/// Inputs to the verified launch and one startup handshake.
pub struct ConnectionOptions<'a> {
    pub launch: LaunchOptions,
    pub hello: HelloOffer<'a>,
    /// Time to verify, launch and read an accepted hello. Defaults to 30 seconds.
    pub startup_timeout: Duration,
    /// Time budget for explicit shutdown and each background cleanup
    /// request. Defaults to 30 seconds.
    ///
    /// A confirmed close uses this budget for the request and process exit.
    pub close_timeout: Duration,
}

impl ConnectionOptions<'_> {
    pub fn new(launch: LaunchOptions) -> Self {
        Self {
            launch,
            hello: HelloOffer::default(),
            startup_timeout: Duration::from_secs(30),
            close_timeout: Duration::from_secs(30),
        }
    }
}

impl ConnectionOptions<'static> {
    /// Opt in to the provisional serial JSON data profile.
    pub fn data_pilot(mut launch: LaunchOptions) -> Self {
        launch.bridge_args.insert(0, "--data-pilot".into());
        let mut options = Self::new(launch);
        options.hello.codecs = &[Codec::Json1];
        options
    }

    /// Opt in to the provisional serial G2 binary data profile.
    ///
    /// The bridge must support binary data. This profile supports bounded
    /// materialized results, query streams with optional row fragments,
    /// explicit transactions, fragmented parameters, flush and commit status.
    /// Choose [Self::data_pilot] for online export.
    pub fn data_pilot_g2(launch: LaunchOptions) -> Self {
        let mut options = Self::data_pilot(launch);
        options.hello.codecs = &[Codec::G2Bin1];
        options
    }
}

#[derive(Debug, Error)]
pub enum ConnectionError {
    #[error(transparent)]
    Launch(#[from] LaunchError),
    #[error(transparent)]
    Hello(#[from] HelloError),
    #[error("the bridge rejected startup")]
    Rejected(StartupRejection),
    #[error("bridge startup timed out")]
    StartupTimeout,
    #[error("bridge shutdown timed out")]
    CloseTimeout,
    #[error("bridge process handles are unavailable")]
    ProcessHandles,
    #[error("could not wait for the bridge: {0}")]
    WaitIo(#[source] io::Error),
    #[error("the bridge wait task failed: {0}")]
    WaitTask(#[source] JoinError),
    #[error("bridge shutdown failed: {0}")]
    BridgeExit(ExitStatus),
    #[error("bridge transport is closed")]
    TransportClosed,
    #[error("bridge request IDs are exhausted")]
    RequestIdsExhausted,
    #[error("control framing failed: {0}")]
    ControlFrame(#[from] FrameError),
    #[error("could not encode a bridge control request")]
    ControlEncode(#[source] serde_json::Error),
    #[error("EOF before the control reply")]
    MissingControlReply,
    #[error("invalid bridge control reply: {0}")]
    InvalidControlReply(&'static str),
    #[error("bridge rejected the control request")]
    Request(RequestError),
    #[error("bridge reported a connection failure")]
    FatalRequest(RequestError),
    #[error("the bridge did not negotiate a supported serial data profile")]
    DataProfileUnavailable,
    #[error("this operation requires the serial JSON data profile")]
    JsonDataRequired,
    #[error("the bridge does not support fragmented parameters")]
    ParamFragmentsUnavailable,
    #[error("could not encode a data request within the negotiated limits")]
    DataEncode(#[source] serde_json::Error),
    #[error("data framing failed: {0}")]
    DataFrame(#[source] FrameError),
    #[error("the data reply decode task failed")]
    DataDecodeTask(#[source] JoinError),
    #[error("EOF before the data completion")]
    MissingDataReply,
    #[error("invalid bridge data reply: {0}")]
    InvalidDataReply(&'static str),
    #[error("inline data result exceeds the pilot result limit")]
    DataResultLimit,
    #[error("bridge reported an operation error")]
    DataRequest(Box<DataRequestError>),
    #[error("the query stream already ended with a request error")]
    QueryStreamFailed,
    /// A deadline for a query or query stream elapsed.
    #[error("the query deadline elapsed")]
    QueryDeadlineElapsed,
    /// A text search or highlight exceeded its absolute deadline.
    #[error("the text request deadline elapsed")]
    TextDeadlineElapsed,
    /// The execution deadline elapsed before statement submission.
    #[error("the execution deadline elapsed before submission")]
    ExecDeadlineElapsed,
    /// A shared write's cancel exchange exceeded the cleanup budget.
    #[error("the shared write cancellation exchange timed out")]
    SharedWriteCancelTimeout,
    /// The begin deadline elapsed and no transaction handle remains active.
    #[error("the transaction begin deadline elapsed")]
    BeginDeadlineElapsed,
    /// The commit deadline elapsed before submission. The transaction is still active.
    #[error("the commit deadline elapsed before submission")]
    CommitDeadlineElapsed,
    #[error("bridge rejected the transaction request")]
    TransactionRequest(Box<TransactionRequestError>),
    #[error("the transaction has already finished")]
    TransactionClosed,
    #[error("invalid maintenance argument: {0}")]
    InvalidMaintenanceArgument(&'static str),
    #[error("the bridge does not support ANKD qualification operations")]
    AnkdUnavailable,
    #[error("invalid ANKD argument: {0}")]
    InvalidAnkdArgument(&'static str),
}

impl ConnectionError {
    /// Return the stable code for a bridge rejection.
    ///
    /// Transport failures and locally produced SDK errors return `None`.
    pub fn typed_code(&self) -> Option<crate::Code> {
        match self {
            Self::Rejected(error) => Some(error.typed_code()),
            Self::Request(error) | Self::FatalRequest(error) => Some(error.typed_code()),
            Self::DataRequest(error) => Some(error.failure.typed_code()),
            Self::TransactionRequest(error) => Some(error.failure.typed_code()),
            _ => None,
        }
    }
}

/// The unique owner of an accepted local bridge process.
///
/// Open and close on a Tokio runtime with process I/O and time enabled. Keep
/// the opening runtime alive while the process exits, including after a close
/// timeout or dropping the connection. Dropping the owner initiates EOF
/// shutdown. The runtime drains the process and reaps it.
pub struct Connection {
    hello: AcceptedHello,
    process: Option<Process>,
    pending_cleanup: Option<PendingCleanup>,
    close_timeout: Duration,
    last_request: u64,
    param_fragments: bool,
    ankd_support: Option<bool>,
    ankd_search_support: Option<bool>,
    ankd_evidence_support: Option<bool>,
    ankd_evidence_status_support: Option<bool>,
    ankd_evidence_choices_support: Option<bool>,
    ankd_evidence_choice_previews_support: Option<bool>,
    ankd_tool_search_support: Option<bool>,
}

impl Connection {
    /// Verify, launch and complete one hello on the provisional serial bridge.
    ///
    /// An interrupted or rejected startup closes stdin and leaves process
    /// cleanup in progress on the opening runtime. Piped stderr is drained
    /// to a sink. Inherited stderr remains visible to the caller.
    pub async fn open(options: ConnectionOptions<'_>) -> Result<Self, ConnectionError> {
        #[cfg(not(any(unix, windows)))]
        {
            drop(options);
            Err(LaunchError::UnsupportedPlatform.into())
        }

        #[cfg(any(unix, windows))]
        {
            let runtime = Handle::try_current().map_err(|_| LaunchError::RuntimeUnavailable)?;
            timeout(options.startup_timeout, async move {
                let child = launch(options.launch).await?;
                let mut process = Process::own(child, runtime);
                let (Some(stdout), Some(stdin)) = (&mut process.stdout, &mut process.stdin) else {
                    return Err(ConnectionError::ProcessHandles);
                };
                let hello = match exchange_hello(stdout, stdin, &options.hello).await? {
                    HelloOutcome::Accepted(hello) => hello,
                    HelloOutcome::Rejected(rejection) => {
                        return Err(ConnectionError::Rejected(rejection));
                    }
                };
                Ok(Self {
                    hello,
                    process: Some(process),
                    pending_cleanup: None,
                    close_timeout: options.close_timeout,
                    last_request: 0,
                    param_fragments: false,
                    ankd_support: None,
                    ankd_search_support: None,
                    ankd_evidence_support: None,
                    ankd_evidence_status_support: None,
                    ankd_evidence_choices_support: None,
                    ankd_evidence_choice_previews_support: None,
                    ankd_tool_search_support: None,
                })
            })
            .await
            .map_err(|_| ConnectionError::StartupTimeout)?
        }
    }

    /// Metadata from the validated startup response.
    pub fn negotiated(&self) -> &AcceptedHello {
        &self.hello
    }

    /// Wait for the bridge to flush its database.
    ///
    /// Once the exchange begins, cancellation or invalid framing closes the
    /// transport and starts EOF shutdown. A matching request error preserves it.
    pub async fn flush(&mut self) -> Result<(), ConnectionError> {
        self.control(Request::Flush, control::empty_end).await
    }

    /// Ask the bridge for the state of an opaque commit token.
    ///
    /// Uses the same cancellation and request error rules as `flush`.
    pub async fn commit_status(
        &mut self,
        token: CommitToken,
    ) -> Result<CommitState, ConnectionError> {
        self.control(Request::CommitStatus(token), control::status_end)
            .await
    }

    /// Publish an online backup of a durable snapshot at a new path.
    ///
    /// The absolute path refers to the bridge host. The bridge writes the
    /// image and its manifest. Dropping an in-progress exchange starts EOF
    /// shutdown. A completed backup can remain published if its reply was lost.
    /// Both serial data profiles support this operation with a matching bridge.
    pub async fn backup(&mut self, path: &Path) -> Result<BackupSummary, ConnectionError> {
        self.data_codec()?;
        let path = maintenance::destination_path(path)?;
        self.maintenance(
            |codec, id, limit| match codec {
                Codec::Json1 => {
                    maintenance::encode(id, "backup", maintenance::BackupRequest { path })
                }
                Codec::G2Bin1 => {
                    g2_request::backup(id, path, limit).map_err(ConnectionError::ControlEncode)
                }
            },
            |codec, body| match codec {
                Codec::Json1 => maintenance::backup_end(body),
                Codec::G2Bin1 => maintenance::backup_end_g2(body),
            },
        )
        .await
    }

    /// Check the database's durable snapshot through its running bridge.
    ///
    /// Inspect the report's `ok` and `problems` fields for integrity findings.
    /// Both serial data profiles support this operation with a matching bridge.
    /// Dropping an in-progress exchange starts EOF shutdown.
    pub async fn check(
        &mut self,
        level: CheckLevel,
        options: CheckOptions,
    ) -> Result<CheckReport, ConnectionError> {
        self.data_codec()?;
        if options.memory_bytes.is_some_and(|bytes| bytes < 0) {
            return Err(ConnectionError::InvalidMaintenanceArgument(
                "check memory must be nonnegative",
            ));
        }
        let request = maintenance::CheckRequest {
            level,
            memory_bytes: options.memory_bytes,
        };
        self.maintenance(
            |codec, id, limit| match codec {
                Codec::Json1 => maintenance::encode(id, "check", request),
                Codec::G2Bin1 => {
                    g2_request::check(id, request, limit).map_err(ConnectionError::ControlEncode)
                }
            },
            |codec, body| match codec {
                Codec::Json1 => maintenance::check_end(level, body),
                Codec::G2Bin1 => maintenance::check_end_g2(level, body),
            },
        )
        .await
    }

    /// Export a durable snapshot to a new absolute LTX1 path on the bridge host.
    ///
    /// The bridge publishes a complete file and returns its counts and digests.
    /// Both serial data profiles support this operation with a matching bridge.
    /// Dropping an in-progress exchange starts EOF shutdown. A completed export
    /// can remain published if its reply was lost.
    pub async fn export(
        &mut self,
        path: &Path,
        options: ExportOptions,
    ) -> Result<ExportReport, ConnectionError> {
        self.data_codec()?;
        let path = maintenance::destination_path(path)?;
        if options
            .max_line_bytes
            .is_some_and(|bytes| !(0..=maintenance::MAX_EXPORT_LINE_BYTES).contains(&bytes))
        {
            return Err(ConnectionError::InvalidMaintenanceArgument(
                "export line limit must be between zero and 1 GiB",
            ));
        }
        let request = maintenance::ExportRequest {
            path,
            max_line_bytes: options.max_line_bytes,
        };
        self.maintenance(
            |codec, id, limit| match codec {
                Codec::Json1 => maintenance::encode(id, "export", request),
                Codec::G2Bin1 => {
                    g2_request::export(id, request, limit).map_err(ConnectionError::ControlEncode)
                }
            },
            |codec, body| match codec {
                Codec::Json1 => maintenance::export_end(body),
                Codec::G2Bin1 => maintenance::export_end_g2(body),
            },
        )
        .await
    }

    async fn maintenance<T>(
        &mut self,
        encode: impl FnOnce(Codec, &str, u32) -> Result<Vec<u8>, ConnectionError>,
        end: impl FnOnce(Codec, &[u8]) -> Result<T, &'static str>,
    ) -> Result<T, ConnectionError> {
        let limit = self.hello.frame_limit;
        self.control_exchange(
            |codec, id| encode(codec, id, limit),
            |codec, id, reply| control::decode_reply_envelope(codec, id, reply, end),
            ConnectionError::Request,
            maintenance::MAX_REPLY_FRAME_BYTES,
        )
        .await
    }

    /// Open a transaction on the latest visible snapshot.
    pub async fn begin_read(&mut self) -> Result<Transaction<'_>, ConnectionError> {
        self.begin_transaction(TransactionMode::Read).await
    }

    /// Open a transaction on the latest durable snapshot.
    pub async fn begin_read_durable(&mut self) -> Result<Transaction<'_>, ConnectionError> {
        self.begin_transaction(TransactionMode::ReadDurable).await
    }

    /// Acquire a write transaction using the configured writer wait policy.
    pub async fn begin_write(&mut self) -> Result<Transaction<'_>, ConnectionError> {
        self.begin_transaction(TransactionMode::Write).await
    }

    /// Acquire a write transaction using an absolute Tokio deadline.
    pub async fn begin_write_until(
        &mut self,
        deadline: Instant,
    ) -> Result<Transaction<'_>, ConnectionError> {
        self.begin_transaction_until(TransactionMode::Write, deadline)
            .await
    }

    /// Attempt to acquire a write transaction without waiting for the writer.
    pub async fn try_begin_write(&mut self) -> Result<Transaction<'_>, ConnectionError> {
        self.begin_transaction(TransactionMode::TryWrite).await
    }

    /// Start a transaction on the negotiated serial data profile.
    pub async fn begin_transaction(
        &mut self,
        mode: TransactionMode,
    ) -> Result<Transaction<'_>, ConnectionError> {
        self.begin(mode, None).await
    }

    /// Start a transaction using an absolute Tokio deadline.
    ///
    /// Expiry before submission skips the request. On expiry while waiting
    /// for a reply, the SDK requests cancellation and waits for the
    /// acknowledgement and begin outcome. A handle received after expiry
    /// is rolled back before returning [ConnectionError::BeginDeadlineElapsed].
    /// Cleanup can extend past the deadline. Older bridges process cancellation
    /// only after the begin operation finishes.
    pub async fn begin_transaction_until(
        &mut self,
        mode: TransactionMode,
        deadline: Instant,
    ) -> Result<Transaction<'_>, ConnectionError> {
        self.begin(mode, Some(deadline)).await
    }

    async fn begin(
        &mut self,
        mode: TransactionMode,
        deadline: Option<Instant>,
    ) -> Result<Transaction<'_>, ConnectionError> {
        let request = TransactionRequest::Begin(mode);
        let (result, expired) = match deadline {
            Some(at) => {
                self.timed_transaction_control(request, DataDeadline::Begin(at))
                    .await?
            }
            None => (self.transaction_control(request).await?, false),
        };
        let TransactionSuccess::Begun(id) = result else {
            unreachable!("begin decoder only returns a transaction ID")
        };
        let mut tx = Transaction {
            connection: self,
            id,
            active: true,
        };
        if expired {
            if let Err(error) = tx.rollback().await {
                if tx.active {
                    tx.connection.begin_eof();
                }
                return Err(error);
            }
            return Err(ConnectionError::BeginDeadlineElapsed);
        }
        Ok(tx)
    }

    /// Read a bounded, materialized result using the negotiated serial data profile.
    ///
    /// A result may use up to 1,024 rows and 1 MiB of header and row frames.
    /// Rows carry supported scalar, collection and graph values.
    /// A completed typed operation error preserves the session. Dropping
    /// the exchange, malformed or unsupported data, exceeding a result
    /// bound, or a transport failure starts EOF shutdown.
    pub async fn query(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Query, text, params, None, &[], None).await
    }

    /// Read a bounded, materialized result with an absolute Tokio deadline.
    ///
    /// An already elapsed deadline skips submission. If the deadline elapses
    /// while awaiting a reply, the SDK requests cancellation and waits for the
    /// acknowledgement and terminal reply before releasing the connection.
    /// A late result returns [ConnectionError::QueryDeadlineElapsed].
    /// The exchange and result limits from [Self::query] still apply.
    /// Cancellation cleanup can outlast the deadline.
    pub async fn query_until(
        &mut self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Query, text, params, None, &[], Some(deadline))
            .await
    }

    /// Query with selected top-level property parameters sent in fragments.
    ///
    /// Each name must appear once and identify a parameter in `params`.
    /// The sum of their G2 encodings must fit the negotiated value limit.
    /// Empty `names` uses the inline query path. The materialized result
    /// limits are the same as for [Self::query].
    pub async fn query_with_fragmented_params(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Query, text, params, None, names, None)
            .await
    }

    /// Query with fragmented parameters and an absolute Tokio deadline.
    ///
    /// Parameter selection follows [Self::query_with_fragmented_params].
    /// Once submission begins, the SDK finishes sending the request before
    /// canceling. Reply and cleanup rules follow [Self::query_until].
    pub async fn query_with_fragmented_params_until(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
        deadline: Instant,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Query, text, params, None, names, Some(deadline))
            .await
    }

    /// Open a serial query stream and read its column header.
    ///
    /// The stream borrows this connection until it is released. This method
    /// supports both serial data profiles. Each row arrives in one negotiated
    /// frame. Asking for another row returns credit for the previous frame.
    pub async fn query_stream(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, None, Kind::Query, &[], None)
            .await
    }

    /// Stream an independent read that can overlap with one other read.
    ///
    /// Requires a preview.24 or later bridge in either data profile.
    /// Parameters and rows fit inline, and each read uses its own snapshot.
    pub async fn query_parallel_stream(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<ParallelQueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, None, Kind::QueryParallel, &[], None)
            .await
            .map(ParallelQueryStream)
    }

    /// Open a query stream with an absolute deadline for its column header.
    ///
    /// An elapsed deadline before submission leaves the connection available.
    /// Once the request is fully sent, the SDK cancels and drains the query if
    /// the header is late. [ConnectionError::QueryDeadlineElapsed] is returned
    /// after that cleanup, even if the query finished while being canceled.
    /// The same deadline can be used with [QueryStream::next_row_until].
    /// Dropping an in-progress exchange starts graceful EOF shutdown.
    pub async fn query_stream_until(
        &mut self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, None, Kind::Query, &[], Some(deadline))
            .await
    }

    /// Open a serial query stream that can assemble rows larger than one frame.
    ///
    /// This opts in to row fragments on compatible bridges. The advertised
    /// result memory and the row encoding format bound each assembly.
    pub async fn query_stream_with_fragments(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, None, Kind::QueryWithFragments, &[], None)
            .await
    }

    /// Apply the header deadline from [Self::query_stream_until] and allow row fragments.
    pub async fn query_stream_with_fragments_until(
        &mut self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(
            text,
            params,
            None,
            Kind::QueryWithFragments,
            &[],
            Some(deadline),
        )
        .await
    }

    /// Stream rows with fragmentation in either direction.
    ///
    /// Selected parameters follow [Self::query_with_fragmented_params].
    /// Oversized output rows follow [Self::query_stream_with_fragments].
    pub async fn query_stream_with_fragmented_params(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, None, Kind::QueryWithFragments, names, None)
            .await
    }

    /// Open a stream with a header deadline and fragmentation in either direction.
    ///
    /// The header wait begins after the request and its fragmented parameters
    /// have been sent. Keep the future alive until the exchange completes.
    pub async fn query_stream_with_fragmented_params_until(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
        deadline: Instant,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(
            text,
            params,
            None,
            Kind::QueryWithFragments,
            names,
            Some(deadline),
        )
        .await
    }

    async fn open_query_stream(
        &mut self,
        text: &str,
        params: &DataParams,
        tx: Option<&str>,
        kind: Kind,
        names: &[&str],
        deadline: Option<Instant>,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        let frames = if kind == Kind::QueryWithFragments {
            StreamFrames::with_fragments(self.hello.result_memory_bytes)
        } else {
            StreamFrames::default()
        };
        let mut exchange = self
            .start_operation(
                kind,
                text,
                params,
                tx,
                names,
                deadline.map(DataDeadline::Query),
            )
            .await?;
        let (frames, frame, bytes) = if let Some(deadline) = deadline {
            let (reply, cancel_id) = exchange.receive_until(deadline, MAX_FRAME_LIMIT).await?;
            if let Some(cancel_id) = cancel_id {
                exchange
                    .drain_cancel(frames, None, cancel_id, Some(reply))
                    .await?;
                return Err(ConnectionError::QueryDeadlineElapsed);
            }
            exchange.decode_stream_frame(frames, reply).await?
        } else {
            exchange.receive_stream(frames).await?
        };
        match frame {
            StreamFrame::Header(columns) => {
                if deadline_elapsed(deadline) {
                    exchange.cancel_stream(frames, Some(&columns)).await?;
                    return Err(ConnectionError::QueryDeadlineElapsed);
                }
                let request = exchange.pause();
                Ok(QueryStream {
                    connection: self,
                    state: QueryStreamState::Reading {
                        request,
                        pending_credit: bytes,
                    },
                    columns,
                    frames,
                })
            }
            StreamFrame::Error(error) => {
                exchange.complete();
                Err(ConnectionError::DataRequest(error))
            }
            StreamFrame::Fatal(error) => Err(ConnectionError::FatalRequest(error)),
            StreamFrame::Row(_)
            | StreamFrame::FragmentedRow { .. }
            | StreamFrame::Fragment
            | StreamFrame::End(_) => Err(data::invalid("query stream ended before its header")),
        }
    }

    /// Execute a statement and receive its rows and optional commit receipt.
    ///
    /// Uses the same profile, bounds and cleanup rules as a query. If the
    /// exchange ends without its terminal reply, the write outcome can be
    /// unknown. A complete error may report commit details and delivered rows.
    pub async fn exec(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Exec, text, params, None, &[], None).await
    }

    /// Execute a statement with an absolute Tokio deadline.
    ///
    /// [ConnectionError::ExecDeadlineElapsed] means the deadline elapsed before
    /// statement submission. After submission, the SDK requests cancellation when
    /// the deadline elapses while awaiting a reply. It waits for the acknowledgement
    /// and terminal outcome before releasing the connection.
    /// The terminal outcome carries the available commit details even when it
    /// arrives after the deadline. The result bounds from [Self::exec] apply.
    pub async fn exec_until(
        &mut self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Exec, text, params, None, &[], Some(deadline))
            .await
    }

    /// Execute a statement with selected top-level parameters sent in fragments.
    ///
    /// Parameter selection follows [Self::query_with_fragmented_params].
    /// Durability and incomplete exchange rules are the same as for [Self::exec].
    pub async fn exec_with_fragmented_params(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Exec, text, params, None, names, None).await
    }

    /// Execute a statement using fragmented parameters and an absolute Tokio deadline.
    ///
    /// Once parameter submission begins, the SDK finishes sending the request
    /// before requesting cancellation. The outcome follows [Self::exec_until].
    pub async fn exec_with_fragmented_params_until(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
        deadline: Instant,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Exec, text, params, None, names, Some(deadline))
            .await
    }

    /// Search an online full-text index using the current read snapshot.
    ///
    /// The serial profiles support exact, prefix and fuzzy search with
    /// up to 1,024 hits. A positive [TextSearchOptions::min_match] sets the
    /// required number of distinct terms for an exact search on bridges
    /// that support it. Results include index entity kind and score.
    /// This follows the same exchange and error rules as [Self::query].
    pub async fn search_text(
        &mut self,
        index: &str,
        query: &str,
        options: &TextSearchOptions,
    ) -> Result<TextSearchResult, ConnectionError> {
        self.search(index, query, options, None, None).await
    }

    /// Search an online full-text index with an absolute Tokio deadline.
    ///
    /// An expired deadline skips submission. After submission the SDK sends
    /// cancel if the result is still pending and drains both replies before
    /// returning [ConnectionError::TextDeadlineElapsed]. Cleanup can outlast
    /// the deadline. An ordinary request error retains its original code.
    /// Dropping the exchange before cleanup starts graceful EOF shutdown.
    pub async fn search_text_until(
        &mut self,
        index: &str,
        query: &str,
        options: &TextSearchOptions,
        deadline: Instant,
    ) -> Result<TextSearchResult, ConnectionError> {
        self.search(index, query, options, None, Some(deadline))
            .await
    }

    /// Locate matching text in an indexed entity using a fresh read snapshot.
    ///
    /// Returned ranges are UTF-8 byte offsets into the original field text.
    /// Fragments contain original text and can be escaped for presentation.
    /// Both serial profiles accept highlighted field replies up to 48 KiB.
    pub async fn highlight(
        &mut self,
        index: &str,
        entity: u64,
        query: &str,
        options: &HighlightOptions,
    ) -> Result<HighlightResult, ConnectionError> {
        self.highlight_request(index, entity, query, options, None, None)
            .await
    }

    /// Locate matching text with the deadline behavior of [Self::search_text_until].
    pub async fn highlight_until(
        &mut self,
        index: &str,
        entity: u64,
        query: &str,
        options: &HighlightOptions,
        deadline: Instant,
    ) -> Result<HighlightResult, ConnectionError> {
        self.highlight_request(index, entity, query, options, None, Some(deadline))
            .await
    }

    fn data_codec(&self) -> Result<Codec, ConnectionError> {
        if self.pending_cleanup.is_none() && !self.process.as_ref().is_some_and(Process::is_open) {
            return Err(ConnectionError::TransportClosed);
        }
        match (self.hello.codec, self.hello.bridge_version.as_str()) {
            (Codec::Json1, data::PROFILE) => Ok(Codec::Json1),
            (Codec::G2Bin1, g2_request::PROFILE) => Ok(Codec::G2Bin1),
            _ => Err(ConnectionError::DataProfileUnavailable),
        }
    }

    async fn data(
        &mut self,
        kind: Kind,
        text: &str,
        params: &DataParams,
        tx: Option<&str>,
        names: &[&str],
        deadline: Option<Instant>,
    ) -> Result<DataResult, ConnectionError> {
        let deadline = deadline.map(|at| match kind {
            Kind::Exec | Kind::ExecParallel => DataDeadline::Exec(at),
            Kind::Query | Kind::QueryWithFragments | Kind::QueryParallel => DataDeadline::Query(at),
        });
        let allows_receipt = matches!(kind, Kind::Exec | Kind::ExecParallel) && tx.is_none();
        let mut frames = ResultFrames::default();
        let exchange = self
            .start_operation(kind, text, params, tx, names, deadline)
            .await?;
        let codec = exchange.codec;
        Self::receive_data_exchange(exchange, MAX_FRAME_LIMIT, deadline, move |reply, id| {
            match codec {
                Codec::Json1 => frames.accept(reply, id, allows_receipt, |frames, body| {
                    frames.data_end(body, allows_receipt)
                }),
                Codec::G2Bin1 => frames.accept_g2(reply, id, allows_receipt),
            }
        })
        .await
    }

    async fn search(
        &mut self,
        index: &str,
        query: &str,
        options: &TextSearchOptions,
        tx: Option<&str>,
        deadline: Option<Instant>,
    ) -> Result<TextSearchResult, ConnectionError> {
        let codec = self.data_codec()?;
        let deadline = deadline.map(DataDeadline::Text);
        let mut frames = ResultFrames::default();
        let exchange = self
            .start_data_exchange(deadline, |id, limit| match codec {
                Codec::Json1 => search::encode(id, index, query, options, tx, limit),
                Codec::G2Bin1 => g2_request::search(id, index, query, options, tx, limit),
            })
            .await?;
        Self::receive_data_exchange(
            exchange,
            search::MAX_REPLY_FRAME_BYTES,
            deadline,
            move |reply, id| match codec {
                Codec::Json1 => frames.accept(reply, id, false, search::end),
                Codec::G2Bin1 => frames.accept_g2_with_end(reply, id, false, search::end_g2),
            },
        )
        .await
    }

    async fn highlight_request(
        &mut self,
        index: &str,
        entity: u64,
        query: &str,
        options: &HighlightOptions,
        tx: Option<&str>,
        deadline: Option<Instant>,
    ) -> Result<HighlightResult, ConnectionError> {
        let codec = self.data_codec()?;
        let deadline = deadline.map(DataDeadline::Text);
        let mut frames = highlight::HighlightFrames::default();
        let exchange = self
            .start_data_exchange(deadline, |id, limit| match codec {
                Codec::Json1 => highlight::encode(id, index, entity, query, options, tx, limit),
                Codec::G2Bin1 => {
                    g2_request::highlight(id, index, entity, query, options, tx, limit)
                }
            })
            .await?;
        Self::receive_data_exchange(
            exchange,
            highlight::MAX_REPLY_FRAME_BYTES,
            deadline,
            move |reply, id| frames.accept(codec, reply, id),
        )
        .await
    }

    async fn receive_data_exchange<T: Send + 'static>(
        mut exchange: DataExchange<'_>,
        max_reply_bytes: u32,
        deadline: Option<DataDeadline>,
        mut accept: impl FnMut(&[u8], &str) -> Result<Reply<T>, ConnectionError> + Send + 'static,
    ) -> Result<T, ConnectionError> {
        let at = deadline.map(DataDeadline::instant);
        let mut cancel = None;
        let mut terminal = None;
        loop {
            let reply = exchange
                .receive_with_cancel(at, max_reply_bytes, &mut cancel)
                .await?;
            let is_target = match &mut cancel {
                Some(cancel) => cancel
                    .target_envelope(
                        exchange.codec,
                        &reply,
                        &exchange.request_id,
                        terminal.is_some(),
                    )?
                    .is_some(),
                None => true,
            };
            if is_target {
                let bytes = reply.len();
                let (decoder, decoded) = accept_data_reply(
                    &exchange.guard.process.runtime,
                    accept,
                    |accept, reply, id| accept(reply, id),
                    reply,
                    &exchange.request_id,
                )
                .await?;
                accept = decoder;
                let expired = deadline.filter(|_| cancel.is_some() || deadline_elapsed(at));
                // An exec terminal can describe a write already applied before cancellation.
                let expired_read = expired.filter(|deadline| {
                    matches!(deadline, DataDeadline::Query(_) | DataDeadline::Text(_))
                });
                match decoded {
                    Reply::Credit if expired.is_none() => exchange.refund(bytes).await?,
                    Reply::Credit => {}
                    Reply::End(value) => {
                        terminal = Some(match expired_read {
                            Some(deadline) => Err(deadline.error()),
                            None => Ok(value),
                        });
                    }
                    Reply::Error(error) => {
                        let error = match expired_read {
                            Some(deadline) if error.failure.code == "CANCELED" => deadline.error(),
                            _ => ConnectionError::DataRequest(error),
                        };
                        terminal = Some(Err(error));
                    }
                    Reply::Fatal(error) => return Err(ConnectionError::FatalRequest(error)),
                }
            }
            if cancel.as_ref().is_none_or(|cancel| cancel.acknowledged)
                && let Some(result) = terminal
            {
                exchange.complete();
                return result;
            }
        }
    }

    async fn start_operation(
        &mut self,
        kind: Kind,
        text: &str,
        params: &DataParams,
        tx: Option<&str>,
        names: &[&str],
        deadline: Option<DataDeadline>,
    ) -> Result<DataExchange<'_>, ConnectionError> {
        let codec = self.data_codec()?;
        let limits = self.hello.value_limits.clone();
        if names.is_empty() {
            return self
                .start_data_exchange(deadline, |id, limit| match codec {
                    Codec::Json1 => {
                        data::encode_operation(id, kind, text, params, tx, limit, &limits)
                    }
                    Codec::G2Bin1 => {
                        g2_request::operation(id, kind, text, params, tx, limit, &limits)
                    }
                })
                .await;
        }

        check_data_deadline(deadline)?;
        self.await_cleanup(deadline).await?;
        let first = next_request_id(self.last_request)?;
        let target = if self.param_fragments {
            first
        } else {
            next_request_id(first)?
        };
        // Validate and size the entire operation before writing a probe or
        // fragment. After the first frame, dropping the exchange closes stdin.
        let mut upload = ParamUpload::prepare_for(
            codec,
            &target.to_string(),
            kind,
            text,
            params,
            names,
            tx,
            self.hello.frame_limit,
            &limits,
        )
        .map_err(ConnectionError::DataEncode)?;
        check_data_deadline(deadline)?;
        if !self.param_fragments {
            match self
                .control(Request::ParamFragments, control::empty_end)
                .await
            {
                Ok(()) => self.param_fragments = true,
                Err(ConnectionError::Request(error)) if error.code == "INVALID_ARGUMENT" => {
                    return Err(ConnectionError::ParamFragmentsUnavailable);
                }
                Err(error) => return Err(error),
            }
            check_data_deadline(deadline)?;
        }
        let mut exchange = self.new_data_exchange(target)?;
        while let Some(frame) = upload.next_frame().map_err(ConnectionError::DataEncode)? {
            exchange.send(frame).await?;
        }
        Ok(exchange)
    }

    async fn start_data_exchange(
        &mut self,
        deadline: Option<DataDeadline>,
        encode: impl FnOnce(&str, u32) -> Result<Vec<u8>, serde_json::Error>,
    ) -> Result<DataExchange<'_>, ConnectionError> {
        check_data_deadline(deadline)?;
        self.await_cleanup(deadline).await?;
        let limit = self.hello.frame_limit;
        let target = next_request_id(self.last_request)?;
        let request_id = target.to_string();
        let request = encode(&request_id, limit).map_err(ConnectionError::DataEncode)?;
        check_data_deadline(deadline)?;
        let mut exchange = self.new_data_exchange(target)?;
        exchange.send(request).await?;
        Ok(exchange)
    }

    fn new_data_exchange(&mut self, target: u64) -> Result<DataExchange<'_>, ConnectionError> {
        self.last_request = target;
        self.resume_data_exchange(DataRequestId::new(target))
    }

    fn resume_data_exchange(
        &mut self,
        request: DataRequestId,
    ) -> Result<DataExchange<'_>, ConnectionError> {
        let process = self
            .process
            .as_mut()
            .ok_or(ConnectionError::TransportClosed)?;
        Ok(DataExchange::new(
            process,
            &mut self.last_request,
            request,
            self.hello.frame_limit,
            self.hello.codec,
        ))
    }

    async fn control<T>(
        &mut self,
        request: Request,
        end: impl FnOnce(crate::hello::Codec, &[u8]) -> Result<T, &'static str>,
    ) -> Result<T, ConnectionError> {
        self.control_exchange(
            |codec, id| Ok(control::encode(codec, id, request)),
            |codec, id, reply| control::decode_reply(codec, id, reply, end),
            ConnectionError::Request,
            MAX_FRAME_LIMIT,
        )
        .await
    }

    async fn transaction_control(
        &mut self,
        request: TransactionRequest<'_>,
    ) -> Result<TransactionSuccess, ConnectionError> {
        self.data_codec()?;
        self.control_exchange(
            |codec, id| {
                transaction_wire::encode_for(codec, id, request)
                    .map_err(ConnectionError::ControlEncode)
            },
            |codec, id, reply| transaction_wire::decode_reply_for(codec, id, reply, request),
            |error| ConnectionError::TransactionRequest(Box::new(error)),
            MAX_FRAME_LIMIT,
        )
        .await
    }

    async fn timed_transaction_control(
        &mut self,
        request: TransactionRequest<'_>,
        deadline: DataDeadline,
    ) -> Result<(TransactionSuccess, bool), ConnectionError> {
        let codec = self.data_codec()?;
        let at = Some(deadline.instant());
        check_data_deadline(Some(deadline))?;
        self.await_cleanup(Some(deadline)).await?;
        let target = next_request_id(self.last_request)?;
        let request_id = target.to_string();
        let frame = transaction_wire::encode_for(codec, &request_id, request)
            .map_err(ConnectionError::ControlEncode)?;
        check_data_deadline(Some(deadline))?;
        let mut exchange = self.new_data_exchange(target)?;
        exchange.send(frame).await?;

        let max_reply_bytes = control::MAX_CONTROL_REPLY_BYTES as u32;
        let mut cancel = None;
        let mut terminal = None;
        loop {
            let reply = exchange
                .receive_with_cancel(at, max_reply_bytes, &mut cancel)
                .await?;
            let is_target = match &mut cancel {
                Some(cancel) => cancel
                    .target_envelope(codec, &reply, &request_id, terminal.is_some())?
                    .is_some(),
                None => true,
            };
            if is_target {
                let completion =
                    transaction_wire::decode_reply_for(codec, &request_id, &reply, request)
                        .map_err(ConnectionError::InvalidControlReply)?;
                terminal = Some(match completion {
                    Completion::End(success) => Ok(success),
                    Completion::Request(error) => Err(error),
                    Completion::Fatal(error) => return Err(ConnectionError::FatalRequest(error)),
                });
            }
            if cancel.as_ref().is_none_or(|cancel| cancel.acknowledged)
                && let Some(result) = terminal
            {
                let expired = cancel.is_some() || deadline_elapsed(at);
                exchange.complete();
                return match result {
                    Ok(success) => Ok((success, expired)),
                    Err(error)
                        if expired
                            && matches!(deadline, DataDeadline::Begin(_))
                            && error.failure.code == "CANCELED" =>
                    {
                        Err(deadline.error())
                    }
                    Err(error) => Err(ConnectionError::TransactionRequest(Box::new(error))),
                };
            }
        }
    }

    async fn control_exchange<T, E>(
        &mut self,
        encode: impl FnOnce(Codec, &str) -> Result<Vec<u8>, ConnectionError>,
        decode: impl FnOnce(Codec, &str, &[u8]) -> Result<Completion<T, E>, &'static str>,
        request_error: impl FnOnce(E) -> ConnectionError,
        max_reply_bytes: u32,
    ) -> Result<T, ConnectionError> {
        self.await_cleanup(None).await?;
        let process = self
            .process
            .as_mut()
            .filter(|process| process.is_open())
            .ok_or(ConnectionError::TransportClosed)?;
        let codec = self.hello.codec;
        let id = next_request_id(self.last_request)?;
        let request_id = id.to_string();
        let request = encode(codec, &request_id)?;
        self.last_request = id;
        process
            .control_exchange(
                &request,
                self.hello.frame_limit,
                max_reply_bytes,
                |reply| decode(codec, &request_id, reply),
                request_error,
            )
            .await
    }

    fn cleanup_on_drop(&mut self, action: CleanupAction) {
        if self.close_timeout.is_zero() {
            self.begin_eof();
            return;
        }
        let codec = self.hello.codec;
        let limit = self.hello.frame_limit;
        let budget = self.close_timeout;
        let (stop, runtime, source) = if let Some(pending) = self.pending_cleanup.take() {
            let Some(stop) = pending.stop else {
                self.pending_cleanup = Some(pending);
                return;
            };
            (stop, pending.runtime, CleanupSource::Pending(pending.task))
        } else {
            let Some(process) = self.process.take() else {
                return;
            };
            if !process.is_open() {
                self.process = Some(process);
                return;
            }
            let (stop, _) = watch::channel(());
            let runtime = process.runtime.clone();
            let source = CleanupSource::Ready(CleanupResult {
                process,
                last_request: self.last_request,
                outcome: Ok(()),
            });
            (stop, runtime, source)
        };
        // The sender stays with the connection. Closing it signals every
        // stage, including a rollback queued behind its stream cancellation.
        let mut shutdown = stop.subscribe();
        let task = runtime.spawn(async move {
            let mut finished = match source {
                CleanupSource::Ready(ready) => ready,
                CleanupSource::Pending(task) => task.await.map_err(ConnectionError::WaitTask)??,
            };
            if finished.outcome.is_err() {
                return Ok(finished);
            }
            let outcome = tokio::select! {
                biased;
                _ = shutdown.changed() => Err(ConnectionError::TransportClosed),
                result = timeout(budget, finished.process.cleanup(action, codec, limit, &mut finished.last_request)) => {
                    result.unwrap_or(Err(ConnectionError::TransportClosed))
                }
            };
            if outcome.is_err() {
                finished.process.begin_eof();
            }
            finished.outcome = outcome;
            Ok(finished)
        });
        self.pending_cleanup = Some(PendingCleanup {
            stop: Some(stop),
            runtime,
            task,
        });
    }

    async fn await_cleanup(
        &mut self,
        deadline: Option<DataDeadline>,
    ) -> Result<(), ConnectionError> {
        let Some(cleanup) = self.pending_cleanup.as_mut() else {
            return Ok(());
        };
        // Keep ownership of the task if this caller stops waiting.
        let finished = match deadline {
            Some(deadline) => timeout_at(deadline.instant(), &mut cleanup.task)
                .await
                .map_err(|_| deadline.error())?,
            None => (&mut cleanup.task).await,
        };
        self.pending_cleanup = None;
        let finished = finished.map_err(ConnectionError::WaitTask)??;
        self.process = Some(finished.process);
        self.last_request = finished.last_request;
        finished.outcome
    }

    fn begin_eof(&mut self) {
        if let Some(process) = &mut self.process {
            process.begin_eof();
        }
    }

    /// Close stdin and wait for the bridge to complete its EOF shutdown.
    ///
    /// If the deadline expires, shutdown and reaping continue in the
    /// background.
    pub async fn close(mut self) -> Result<(), ConnectionError> {
        timeout(self.close_timeout, self.wait_for_bridge_exit())
            .await
            .map_err(|_| ConnectionError::CloseTimeout)?
    }

    /// Send `close` and await the bridge's confirmation and successful exit.
    ///
    /// Both the exchange and process exit share the configured close timeout.
    /// A bridge rejection is returned with its original error metadata.
    /// On error, timeout, or a dropped future, EOF cleanup and process reaping
    /// continue on the opening runtime.
    pub async fn close_confirmed(mut self) -> Result<(), ConnectionError> {
        if self.close_timeout.is_zero() {
            return Err(ConnectionError::CloseTimeout);
        }
        timeout(self.close_timeout, async {
            self.control(Request::Close, control::empty_end).await?;
            self.wait_for_bridge_exit().await
        })
        .await
        .map_err(|_| ConnectionError::CloseTimeout)?
    }

    async fn wait_for_bridge_exit(&mut self) -> Result<(), ConnectionError> {
        if let Some(cleanup) = &mut self.pending_cleanup {
            // Plain close retains its EOF behavior during cleanup.
            drop(cleanup.stop.take());
            self.await_cleanup(None).await.or_else(|error| {
                if self.process.is_some() {
                    Ok(())
                } else {
                    Err(error)
                }
            })?;
        }
        let finishing = self
            .process
            .as_mut()
            .and_then(Process::finish_eof)
            .ok_or(ConnectionError::ProcessHandles)?;
        let status = finishing.await.map_err(ConnectionError::WaitTask)??;
        if !status.success() {
            return Err(ConnectionError::BridgeExit(status));
        }
        Ok(())
    }
}

/// A single transaction borrowing its connection exclusively.
///
/// Explicit commit and rollback leave the connection available when the
/// guard is released. Dropping an idle unfinished transaction schedules
/// rollback on the opening runtime. The next operation waits for the
/// rollback reply. An incomplete exchange or failed cleanup starts EOF
/// shutdown. Dropping an in-progress commit can leave its outcome unknown.
#[must_use = "finish the transaction with commit or rollback"]
pub struct Transaction<'a> {
    connection: &'a mut Connection,
    id: String,
    active: bool,
}

impl Transaction<'_> {
    /// Query the transaction's snapshot, including its own writes.
    pub async fn query(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Query, text, params, &[], None).await
    }

    /// Query this transaction with [Connection::query_until]'s deadline and limits.
    pub async fn query_until(
        &mut self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Query, text, params, &[], Some(deadline))
            .await
    }

    /// Query this transaction using selected fragmented parameters.
    pub async fn query_with_fragmented_params(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Query, text, params, names, None).await
    }

    /// Query this transaction with fragmented parameters and an absolute deadline.
    pub async fn query_with_fragmented_params_until(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
        deadline: Instant,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Query, text, params, names, Some(deadline))
            .await
    }

    /// Stream rows from the transaction's snapshot, including its own writes.
    pub async fn query_stream(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, Kind::Query, &[], None)
            .await
    }

    /// Stream rows from this transaction with [Connection::query_stream_until]'s header deadline.
    pub async fn query_stream_until(
        &mut self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, Kind::Query, &[], Some(deadline))
            .await
    }

    /// Stream rows from this transaction with row fragment support.
    pub async fn query_stream_with_fragments(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, Kind::QueryWithFragments, &[], None)
            .await
    }

    /// Stream rows from this transaction with a header deadline and row fragments.
    pub async fn query_stream_with_fragments_until(
        &mut self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, Kind::QueryWithFragments, &[], Some(deadline))
            .await
    }

    /// Stream rows in this transaction with fragmentation in either direction.
    pub async fn query_stream_with_fragmented_params(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(text, params, Kind::QueryWithFragments, names, None)
            .await
    }

    /// Stream rows from this transaction with a header deadline and fragmentation in either direction.
    pub async fn query_stream_with_fragmented_params_until(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
        deadline: Instant,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        self.open_query_stream(
            text,
            params,
            Kind::QueryWithFragments,
            names,
            Some(deadline),
        )
        .await
    }

    async fn open_query_stream(
        &mut self,
        text: &str,
        params: &DataParams,
        kind: Kind,
        names: &[&str],
        deadline: Option<Instant>,
    ) -> Result<QueryStream<'_>, ConnectionError> {
        if !self.active {
            return Err(ConnectionError::TransactionClosed);
        }
        self.connection
            .open_query_stream(text, params, Some(&self.id), kind, names, deadline)
            .await
    }

    /// Execute a statement within the transaction. Only commit can return
    /// a transaction receipt. Resolve statement errors with an explicit
    /// rollback or by dropping the guard if the transaction cannot proceed.
    pub async fn exec(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Exec, text, params, &[], None).await
    }

    /// Execute in this transaction using [Connection::exec_until]'s deadline rules.
    ///
    /// The terminal outcome describes the statement inside this transaction.
    /// Use [Self::commit] to obtain the transaction receipt or [Self::rollback]
    /// to discard the transaction's writes.
    pub async fn exec_until(
        &mut self,
        text: &str,
        params: &DataParams,
        deadline: Instant,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Exec, text, params, &[], Some(deadline))
            .await
    }

    /// Execute in this transaction using selected fragmented parameters.
    pub async fn exec_with_fragmented_params(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Exec, text, params, names, None).await
    }

    /// Execute in this transaction using fragmented parameters and an absolute deadline.
    ///
    /// Submission rules follow [Connection::exec_with_fragmented_params_until].
    pub async fn exec_with_fragmented_params_until(
        &mut self,
        text: &str,
        params: &DataParams,
        names: &[&str],
        deadline: Instant,
    ) -> Result<DataResult, ConnectionError> {
        self.data(Kind::Exec, text, params, names, Some(deadline))
            .await
    }

    async fn data(
        &mut self,
        kind: Kind,
        text: &str,
        params: &DataParams,
        names: &[&str],
        deadline: Option<Instant>,
    ) -> Result<DataResult, ConnectionError> {
        if !self.active {
            return Err(ConnectionError::TransactionClosed);
        }
        self.connection
            .data(kind, text, params, Some(&self.id), names, deadline)
            .await
    }

    /// Search an online full-text index in the transaction's snapshot,
    /// including its own writes.
    pub async fn search_text(
        &mut self,
        index: &str,
        query: &str,
        options: &TextSearchOptions,
    ) -> Result<TextSearchResult, ConnectionError> {
        if !self.active {
            return Err(ConnectionError::TransactionClosed);
        }
        self.connection
            .search(index, query, options, Some(&self.id), None)
            .await
    }

    /// Search within this transaction with [Connection::search_text_until]'s deadline.
    pub async fn search_text_until(
        &mut self,
        index: &str,
        query: &str,
        options: &TextSearchOptions,
        deadline: Instant,
    ) -> Result<TextSearchResult, ConnectionError> {
        if !self.active {
            return Err(ConnectionError::TransactionClosed);
        }
        self.connection
            .search(index, query, options, Some(&self.id), Some(deadline))
            .await
    }

    /// Locate matching text in this transaction's snapshot, including its own writes.
    pub async fn highlight(
        &mut self,
        index: &str,
        entity: u64,
        query: &str,
        options: &HighlightOptions,
    ) -> Result<HighlightResult, ConnectionError> {
        if !self.active {
            return Err(ConnectionError::TransactionClosed);
        }
        self.connection
            .highlight_request(index, entity, query, options, Some(&self.id), None)
            .await
    }

    /// Highlight text within this transaction with [Connection::highlight_until]'s deadline.
    pub async fn highlight_until(
        &mut self,
        index: &str,
        entity: u64,
        query: &str,
        options: &HighlightOptions,
        deadline: Instant,
    ) -> Result<HighlightResult, ConnectionError> {
        if !self.active {
            return Err(ConnectionError::TransactionClosed);
        }
        self.connection
            .highlight_request(
                index,
                entity,
                query,
                options,
                Some(&self.id),
                Some(deadline),
            )
            .await
    }

    /// Commit and return the bridge's complete receipt.
    ///
    /// A matching retryable admission error leaves the handle usable. A
    /// sealed outcome such as `COMMIT_PENDING` terminates the handle and
    /// exposes the token for `Connection::commit_status`. No automatic
    /// attempt is made. Release the guard before using the connection again.
    pub async fn commit(&mut self) -> Result<TransactionReceipt, ConnectionError> {
        match self.finish(true, None).await? {
            TransactionSuccess::Committed(receipt) => Ok(receipt),
            _ => unreachable!("commit decoder only returns a receipt"),
        }
    }

    /// Commit with an absolute Tokio deadline and preserve the bridge outcome.
    ///
    /// [ConnectionError::CommitDeadlineElapsed] means the SDK skipped the
    /// request before submission. The transaction remains usable.
    /// After submission, expiry requests cancellation. The SDK waits for
    /// the acknowledgement and the actual commit conclusion, which can
    /// outlast the deadline. The normal commit rules determine whether the
    /// transaction remains active and which token to use for status lookup.
    pub async fn commit_until(
        &mut self,
        deadline: Instant,
    ) -> Result<TransactionReceipt, ConnectionError> {
        match self.finish(true, Some(deadline)).await? {
            TransactionSuccess::Committed(receipt) => Ok(receipt),
            _ => unreachable!("commit decoder only returns a receipt"),
        }
    }

    /// Roll back the transaction and release its resources in the bridge.
    pub async fn rollback(&mut self) -> Result<(), ConnectionError> {
        match self.finish(false, None).await? {
            TransactionSuccess::RolledBack => Ok(()),
            _ => unreachable!("rollback decoder only returns an empty completion"),
        }
    }

    async fn finish(
        &mut self,
        commit: bool,
        deadline: Option<Instant>,
    ) -> Result<TransactionSuccess, ConnectionError> {
        if !self.active {
            return Err(ConnectionError::TransactionClosed);
        }
        let request = if commit {
            TransactionRequest::Commit(&self.id)
        } else {
            TransactionRequest::Rollback(&self.id)
        };
        let result = match deadline {
            Some(at) => self
                .connection
                .timed_transaction_control(request, DataDeadline::Commit(at))
                .await
                .map(|(success, _)| success),
            None => self.connection.transaction_control(request).await,
        };
        match &result {
            Ok(_) => self.active = false,
            Err(ConnectionError::TransactionRequest(error)) if !error.failure.retryable => {
                self.active = false;
                // A failed cleanup can leave an inaccessible bridge slot.
                // Let EOF retire it when the reply establishes no outcome.
                if !error.transaction_rolled_back
                    && error.commit_id.is_none()
                    && error.token.is_none()
                    && error.failure.code != "TX_CLOSED"
                {
                    self.connection.begin_eof();
                }
            }
            _ => {}
        }
        result
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.active {
            self.connection
                .cleanup_on_drop(CleanupAction::Rollback(std::mem::take(&mut self.id)));
        }
    }
}

/// Terminal outcome of an explicit query stream cancellation.
#[derive(Debug, PartialEq, Eq)]
pub enum QueryCancellation {
    /// The bridge ended the query with `CANCELED`.
    Canceled,
    /// The query reached its normal conclusion before cancellation took effect.
    Completed(DataStats),
}

/// A query stream with the option to materialize a second independent read.
#[must_use = "read, finish or cancel the parallel query stream"]
pub struct ParallelQueryStream<'a>(QueryStream<'a>);

impl ParallelQueryStream<'_> {
    /// Column metadata from the first query.
    pub fn columns(&self) -> &[DataColumn] {
        self.0.columns()
    }

    /// Read the next row of the first query.
    pub async fn next_row(&mut self) -> Result<Option<Vec<DataValue>>, ConnectionError> {
        self.0.next_row().await
    }

    /// Read the next row with [QueryStream::next_row_until]'s deadline semantics.
    pub async fn next_row_until(
        &mut self,
        deadline: Instant,
    ) -> Result<Option<Vec<DataValue>>, ConnectionError> {
        self.0.next_row_until(deadline).await
    }

    /// Drain the first query and return its terminal statistics.
    pub async fn finish(self) -> Result<DataStats, ConnectionError> {
        self.0.finish().await
    }

    /// Cancel the first query and release the connection borrow.
    pub async fn cancel(self) -> Result<QueryCancellation, ConnectionError> {
        self.0.cancel().await
    }

    /// Look up a commit while the first query is paused.
    pub async fn commit_status(
        &mut self,
        token: CommitToken,
    ) -> Result<CommitState, ConnectionError> {
        self.0.commit_status(token).await
    }

    /// Materialize a second read without advancing the first query.
    ///
    /// The second result uses [Connection::query]'s row and byte limits.
    /// A complete request error leaves the first query available. If the
    /// first query ends during this call, its conclusion is retained for
    /// the next stream call. An incomplete exchange starts EOF shutdown.
    pub async fn query_parallel(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<DataResult, ConnectionError> {
        self.0.materialize_parallel(text, params).await
    }
}

/// Rows from an inline serial query, borrowed from a connection or transaction.
///
/// Read rows with [Self::next_row] and use [Self::finish] to collect terminal
/// statistics. Use [Self::cancel] between reads to stop early and release the
/// borrow. Dropping a paused stream starts background cancellation. The
/// next operation waits for both replies before using the connection.
/// Interrupting a row read in progress starts graceful EOF shutdown.
#[must_use = "read, finish or explicitly cancel the query stream"]
pub struct QueryStream<'a> {
    connection: &'a mut Connection,
    state: QueryStreamState,
    columns: Vec<DataColumn>,
    frames: StreamFrames,
}

enum QueryStreamState {
    Reading {
        request: DataRequestId,
        pending_credit: usize,
    },
    Complete(DataStats),
    BufferedError(Box<DataRequestError>),
    Failed,
    Interrupted,
}

impl QueryStreamState {
    fn after_side_request(
        mut exchange: DataExchange<'_>,
        pending_credit: usize,
        terminal: Option<Self>,
        columns: &[DataColumn],
    ) -> Self {
        if let Some(mut terminal) = terminal {
            if let Self::BufferedError(error) = &mut terminal {
                error.columns = Some(columns.to_vec());
            }
            exchange.complete();
            terminal
        } else {
            Self::Reading {
                request: exchange.pause(),
                pending_credit,
            }
        }
    }
}

impl QueryStream<'_> {
    /// Column metadata from the query header.
    pub fn columns(&self) -> &[DataColumn] {
        &self.columns
    }

    /// Look up a commit token while this stream is paused between reads.
    ///
    /// This control request leaves row credit unchanged. A query conclusion
    /// received first is retained for the next row read or cancellation.
    /// Older bridges can reject the lookup with a scoped RESOURCE_LIMIT
    /// error, leaving the stream usable. Interrupting the exchange starts
    /// graceful EOF shutdown.
    pub async fn commit_status(
        &mut self,
        token: CommitToken,
    ) -> Result<CommitState, ConnectionError> {
        let state = std::mem::replace(&mut self.state, QueryStreamState::Interrupted);
        let QueryStreamState::Reading {
            request,
            pending_credit,
        } = state
        else {
            self.state = state;
            return self.connection.commit_status(token).await;
        };
        let mut exchange = self.connection.resume_data_exchange(request)?;
        let codec = exchange.codec;
        let id = next_request_id(*exchange.last_request)?;
        let status_id = id.to_string();
        *exchange.last_request = id;
        exchange
            .send(control::encode(
                codec,
                &status_id,
                Request::CommitStatus(token),
            ))
            .await?;

        let mut terminal = None;
        let status = loop {
            let reply = exchange
                .receive_reply(control::MAX_CONTROL_REPLY_BYTES as u32)
                .await?;
            let envelope = data::decode_envelope(codec, &reply)?;
            if envelope.id == status_id.as_bytes() || envelope.id.is_empty() {
                break match control::decode_reply(codec, &status_id, &reply, control::status_end)
                    .map_err(ConnectionError::InvalidControlReply)?
                {
                    Completion::End(state) => Ok(state),
                    Completion::Request(error) => Err(ConnectionError::Request(error)),
                    Completion::Fatal(error) => return Err(ConnectionError::FatalRequest(error)),
                };
            }
            if envelope.id != exchange.request_id.as_bytes() {
                return Err(data::invalid(
                    "unexpected frame during stream commit status",
                ));
            }
            accept_paused_terminal(
                &mut self.frames,
                &mut terminal,
                codec,
                envelope,
                &exchange.request_id,
            )?;
        };
        self.state =
            QueryStreamState::after_side_request(exchange, pending_credit, terminal, &self.columns);
        status
    }

    async fn materialize_parallel(
        &mut self,
        text: &str,
        params: &DataParams,
    ) -> Result<DataResult, ConnectionError> {
        if !matches!(self.state, QueryStreamState::Reading { .. }) {
            return self
                .connection
                .data(Kind::QueryParallel, text, params, None, &[], None)
                .await;
        }
        let codec = self.connection.data_codec()?;
        let target = next_request_id(self.connection.last_request)?;
        let id = target.to_string();
        let limit = self.connection.hello.frame_limit;
        let limits = &self.connection.hello.value_limits;
        let request = encode_parallel_read(codec, &id, text, params, limit, limits)?;

        let QueryStreamState::Reading {
            request: primary,
            pending_credit,
        } = std::mem::replace(&mut self.state, QueryStreamState::Interrupted)
        else {
            unreachable!("the first query is paused");
        };
        let mut exchange = self.connection.resume_data_exchange(primary)?;
        *exchange.last_request = target;
        exchange.send(request).await?;
        let mut frames = ParallelReadFrames {
            primary_id: exchange.request_id.clone(),
            primary: std::mem::take(&mut self.frames),
            primary_terminal: None,
            secondary: ResultFrames::default(),
        };
        let result = loop {
            let reply = exchange.receive_reply(MAX_FRAME_LIMIT).await?;
            let bytes = reply.len();
            let (next, decoded) = accept_data_reply(
                &exchange.guard.process.runtime,
                frames,
                move |frames, reply, secondary| frames.accept(codec, reply, secondary),
                reply,
                &id,
            )
            .await?;
            frames = next;
            match decoded {
                None => {}
                Some(Reply::Credit) => exchange.refund_to(target, bytes).await?,
                Some(Reply::End(result)) => break Ok(result),
                Some(Reply::Error(error)) => break Err(ConnectionError::DataRequest(error)),
                Some(Reply::Fatal(error)) => return Err(ConnectionError::FatalRequest(error)),
            }
        };
        self.frames = frames.primary;
        self.state = QueryStreamState::after_side_request(
            exchange,
            pending_credit,
            frames.primary_terminal,
            &self.columns,
        );
        result
    }

    /// Return the next owned row, or `None` after the terminal success.
    ///
    /// The stream does not retain delivered rows. Dropping a pending read
    /// starts EOF shutdown. A complete request error preserves the connection.
    /// After that error, further reads return `ConnectionError::QueryStreamFailed`.
    pub async fn next_row(&mut self) -> Result<Option<Vec<DataValue>>, ConnectionError> {
        self.read_row(None).await
    }

    /// Read one row with an absolute deadline on the Tokio clock.
    ///
    /// When the deadline expires, the SDK requests cancellation and discards
    /// in-flight rows while draining the query and cancellation replies.
    /// This cleanup can outlast the deadline.
    /// If the bridge confirms cancellation, this returns
    /// [ConnectionError::QueryDeadlineElapsed] and ends the stream. The
    /// connection and transaction are available when the stream is released.
    /// If the query completed first, this returns `None` and preserves the
    /// statistics for [Self::finish]. Dropping an in-progress call starts EOF
    /// shutdown.
    pub async fn next_row_until(
        &mut self,
        deadline: Instant,
    ) -> Result<Option<Vec<DataValue>>, ConnectionError> {
        self.read_row(Some(deadline)).await
    }

    async fn read_row(
        &mut self,
        deadline: Option<Instant>,
    ) -> Result<Option<Vec<DataValue>>, ConnectionError> {
        // Keep the guard in the future across both pipe operations. A cancelled
        // future can leave a partial credit or frame in the transport.
        let (request, pending_credit) =
            match std::mem::replace(&mut self.state, QueryStreamState::Interrupted) {
                QueryStreamState::Reading {
                    request,
                    pending_credit,
                } => (request, pending_credit),
                done @ QueryStreamState::Complete(_) => {
                    self.state = done;
                    return Ok(None);
                }
                QueryStreamState::BufferedError(error) => {
                    self.state = QueryStreamState::Failed;
                    return Err(ConnectionError::DataRequest(error));
                }
                QueryStreamState::Failed => {
                    self.state = QueryStreamState::Failed;
                    return Err(ConnectionError::QueryStreamFailed);
                }
                QueryStreamState::Interrupted => return Err(ConnectionError::TransportClosed),
            };
        let mut exchange = self.connection.resume_data_exchange(request)?;
        let expired = || deadline_elapsed(deadline);
        let mut credit = pending_credit;
        let mut frames = std::mem::take(&mut self.frames);
        let cancellation = loop {
            if expired() {
                break exchange.cancel_stream(frames, Some(&self.columns)).await;
            }
            exchange.refund(credit).await?;
            let (next_frames, frame, bytes) = if let Some(deadline) = deadline {
                let (reply, cancel_id) = exchange.receive_until(deadline, MAX_FRAME_LIMIT).await?;
                if let Some(cancel_id) = cancel_id {
                    break exchange
                        .drain_cancel(frames, Some(&self.columns), cancel_id, Some(reply))
                        .await;
                }
                exchange.decode_stream_frame(frames, reply).await?
            } else {
                exchange.receive_stream(frames).await?
            };
            frames = next_frames;
            let row = match frame {
                StreamFrame::Fragment => {
                    credit = bytes;
                    continue;
                }
                StreamFrame::Row(row) => row,
                StreamFrame::FragmentedRow { payload, width } => {
                    exchange.decode_fragmented_row(payload, width).await?
                }
                StreamFrame::End(stats) => {
                    exchange.complete();
                    self.state = QueryStreamState::Complete(stats);
                    return Ok(None);
                }
                StreamFrame::Error(mut error) => {
                    exchange.complete();
                    self.state = QueryStreamState::Failed;
                    error.columns = Some(self.columns.clone());
                    return Err(ConnectionError::DataRequest(error));
                }
                StreamFrame::Fatal(error) => return Err(ConnectionError::FatalRequest(error)),
                StreamFrame::Header(_) => {
                    return Err(data::invalid("duplicate query stream header"));
                }
            };
            if expired() {
                break exchange.cancel_stream(frames, Some(&self.columns)).await;
            }
            self.frames = frames;
            self.state = QueryStreamState::Reading {
                request: exchange.pause(),
                pending_credit: bytes,
            };
            return Ok(Some(row));
        };
        match cancellation {
            Ok(QueryCancellation::Completed(stats)) => {
                self.state = QueryStreamState::Complete(stats);
                Ok(None)
            }
            Ok(QueryCancellation::Canceled) => {
                self.state = QueryStreamState::Failed;
                Err(ConnectionError::QueryDeadlineElapsed)
            }
            Err(error) => {
                if matches!(error, ConnectionError::DataRequest(_)) {
                    self.state = QueryStreamState::Failed;
                }
                Err(error)
            }
        }
    }

    /// Drain unread rows, return the terminal statistics and release the borrow.
    pub async fn finish(mut self) -> Result<DataStats, ConnectionError> {
        while self.next_row().await?.is_some() {}
        match std::mem::replace(&mut self.state, QueryStreamState::Interrupted) {
            QueryStreamState::Complete(stats) => Ok(stats),
            _ => unreachable!("next_row only returns None after terminal success"),
        }
    }

    /// Request cancellation, discard in-flight rows and release the borrow.
    ///
    /// The exchange waits for both the cancellation acknowledgement and the
    /// target's terminal response. A complete response preserves the connection
    /// and its transaction. A query that completed first returns its statistics.
    /// Interrupting the cancellation exchange starts graceful EOF shutdown.
    pub async fn cancel(mut self) -> Result<QueryCancellation, ConnectionError> {
        let request = match std::mem::replace(&mut self.state, QueryStreamState::Interrupted) {
            QueryStreamState::Reading { request, .. } => request,
            QueryStreamState::Complete(stats) => return Ok(QueryCancellation::Completed(stats)),
            QueryStreamState::BufferedError(error) => {
                return Err(ConnectionError::DataRequest(error));
            }
            QueryStreamState::Failed => return Err(ConnectionError::QueryStreamFailed),
            QueryStreamState::Interrupted => return Err(ConnectionError::TransportClosed),
        };
        self.connection
            .resume_data_exchange(request)?
            .cancel_stream(std::mem::take(&mut self.frames), Some(&self.columns))
            .await
    }
}

impl Drop for QueryStream<'_> {
    fn drop(&mut self) {
        if let QueryStreamState::Reading { request, .. } =
            std::mem::replace(&mut self.state, QueryStreamState::Interrupted)
        {
            self.connection
                .cleanup_on_drop(CleanupAction::CancelStream {
                    request,
                    frames: Box::new(std::mem::take(&mut self.frames)),
                });
        }
    }
}

fn accept_paused_terminal(
    frames: &mut StreamFrames,
    terminal: &mut Option<QueryStreamState>,
    codec: Codec,
    envelope: control::Envelope<'_>,
    id: &str,
) -> Result<(), ConnectionError> {
    // The first query's latest frame still has outstanding credit.
    if terminal.is_some() || !matches!(envelope.kind, b"end" | b"error") {
        return Err(data::invalid("unexpected frame for paused query"));
    }
    *terminal = Some(match frames.accept_envelope(codec, envelope, id)? {
        StreamFrame::End(stats) => QueryStreamState::Complete(stats),
        StreamFrame::Error(error) => QueryStreamState::BufferedError(error),
        _ => return Err(data::invalid("expected a paused query conclusion")),
    });
    Ok(())
}

struct ParallelReadFrames {
    primary_id: String,
    primary: StreamFrames,
    primary_terminal: Option<QueryStreamState>,
    secondary: ResultFrames,
}

impl ParallelReadFrames {
    fn accept(
        &mut self,
        codec: Codec,
        reply: &[u8],
        secondary: &str,
    ) -> Result<Option<Reply<DataResult>>, ConnectionError> {
        let envelope = data::decode_envelope(codec, reply)?;
        if envelope.id == self.primary_id.as_bytes() {
            accept_paused_terminal(
                &mut self.primary,
                &mut self.primary_terminal,
                codec,
                envelope,
                &self.primary_id,
            )?;
            return Ok(None);
        }
        if envelope.id != secondary.as_bytes()
            && !(envelope.id.is_empty() && envelope.kind == b"error")
        {
            return Err(data::invalid(
                "unexpected response ID during parallel query",
            ));
        }
        self.secondary
            .accept_result_envelope(codec, envelope, reply.len(), false)
            .map(Some)
    }
}

struct CancelStreamFrames {
    stream: StreamFrames,
    cancel: CancelReply,
    late_columns: Option<Vec<DataColumn>>,
    target: Option<Result<QueryCancellation, Box<DataRequestError>>>,
}

impl CancelStreamFrames {
    fn accept(
        &mut self,
        codec: Codec,
        bytes: &[u8],
        target_id: &str,
    ) -> Result<Option<(Vec<u8>, usize)>, ConnectionError> {
        let Some(envelope) =
            self.cancel
                .target_envelope(codec, bytes, target_id, self.target.is_some())?
        else {
            return Ok(None);
        };
        match self.stream.accept_envelope(codec, envelope, target_id)? {
            StreamFrame::End(stats) => self.target = Some(Ok(QueryCancellation::Completed(stats))),
            StreamFrame::Error(error) if error.failure.code == "CANCELED" => {
                self.target = Some(Ok(QueryCancellation::Canceled));
            }
            StreamFrame::Error(error) => self.target = Some(Err(error)),
            StreamFrame::Fatal(error) => return Err(ConnectionError::FatalRequest(error)),
            StreamFrame::Header(columns) => self.late_columns = Some(columns),
            StreamFrame::FragmentedRow { payload, width } => return Ok(Some((payload, width))),
            StreamFrame::Row(_) | StreamFrame::Fragment => {}
        }
        Ok(None)
    }
}

struct CancelReply {
    id: String,
    acknowledged: bool,
}

impl CancelReply {
    fn new(id: String) -> Self {
        Self {
            id,
            acknowledged: false,
        }
    }

    fn accept_ack(&mut self, codec: Codec, bytes: &[u8]) -> Result<(), ConnectionError> {
        if self.acknowledged {
            return Err(ConnectionError::InvalidControlReply(
                "duplicate cancellation acknowledgement",
            ));
        }
        let reply = control::decode_reply(codec, &self.id, bytes, control::empty_end)
            .map_err(ConnectionError::InvalidControlReply)?;
        match reply {
            Completion::End(()) => {
                self.acknowledged = true;
                Ok(())
            }
            Completion::Request(error) => Err(ConnectionError::Request(error)),
            Completion::Fatal(error) => Err(ConnectionError::FatalRequest(error)),
        }
    }

    fn target_envelope<'a>(
        &mut self,
        codec: Codec,
        bytes: &'a [u8],
        target_id: &str,
        target_done: bool,
    ) -> Result<Option<control::Envelope<'a>>, ConnectionError> {
        let envelope = data::decode_envelope(codec, bytes)?;
        if envelope.id == self.id.as_bytes() {
            self.accept_ack(codec, bytes)?;
            return Ok(None);
        }
        if envelope.id == target_id.as_bytes() {
            if target_done {
                return Err(data::invalid("unexpected response after target completion"));
            }
        } else if !(envelope.id.is_empty() && envelope.kind == b"error") {
            return Err(data::invalid("unexpected response ID during cancellation"));
        }
        Ok(Some(envelope))
    }
}

fn encode_parallel_read(
    codec: Codec,
    id: &str,
    text: &str,
    params: &DataParams,
    limit: u32,
    limits: &ValueLimits,
) -> Result<Vec<u8>, ConnectionError> {
    encode_parallel_operation(codec, id, Kind::QueryParallel, text, params, limit, limits)
}

fn encode_parallel_operation(
    codec: Codec,
    id: &str,
    kind: Kind,
    text: &str,
    params: &DataParams,
    limit: u32,
    limits: &ValueLimits,
) -> Result<Vec<u8>, ConnectionError> {
    match codec {
        Codec::Json1 => data::encode_operation(id, kind, text, params, None, limit, limits),
        Codec::G2Bin1 => g2_request::operation(id, kind, text, params, None, limit, limits),
    }
    .map_err(ConnectionError::DataEncode)
}

fn next_request_id(last: u64) -> Result<u64, ConnectionError> {
    last.checked_add(1)
        .ok_or(ConnectionError::RequestIdsExhausted)
}

fn deadline_elapsed(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|at| Instant::now() >= at)
}

#[derive(Clone, Copy)]
enum DataDeadline {
    Query(Instant),
    Text(Instant),
    Exec(Instant),
    Begin(Instant),
    Commit(Instant),
}

impl DataDeadline {
    fn instant(self) -> Instant {
        match self {
            Self::Query(at)
            | Self::Text(at)
            | Self::Exec(at)
            | Self::Begin(at)
            | Self::Commit(at) => at,
        }
    }

    fn error(self) -> ConnectionError {
        match self {
            Self::Query(_) => ConnectionError::QueryDeadlineElapsed,
            Self::Text(_) => ConnectionError::TextDeadlineElapsed,
            Self::Exec(_) => ConnectionError::ExecDeadlineElapsed,
            Self::Begin(_) => ConnectionError::BeginDeadlineElapsed,
            Self::Commit(_) => ConnectionError::CommitDeadlineElapsed,
        }
    }
}

fn check_data_deadline(deadline: Option<DataDeadline>) -> Result<(), ConnectionError> {
    match deadline {
        Some(deadline) if Instant::now() >= deadline.instant() => Err(deadline.error()),
        _ => Ok(()),
    }
}

#[derive(Clone)]
struct DataRequestId {
    target: u64,
    request_id: String,
}

impl DataRequestId {
    fn new(target: u64) -> Self {
        Self {
            target,
            request_id: target.to_string(),
        }
    }
}

struct DataExchange<'a> {
    guard: Exchange<'a>,
    last_request: &'a mut u64,
    request_id: String,
    target: u64,
    limit: u32,
    codec: Codec,
}

impl<'a> DataExchange<'a> {
    fn new(
        process: &'a mut Process,
        last_request: &'a mut u64,
        request: DataRequestId,
        limit: u32,
        codec: Codec,
    ) -> Self {
        Self {
            guard: Exchange {
                process,
                completed: false,
            },
            last_request,
            request_id: request.request_id,
            target: request.target,
            limit,
            codec,
        }
    }

    // Transfer responsibility for the active request at a frame boundary.
    fn pause(mut self) -> DataRequestId {
        self.complete();
        DataRequestId {
            target: self.target,
            request_id: self.request_id,
        }
    }

    async fn cancel_stream(
        &mut self,
        stream: StreamFrames,
        columns: Option<&[DataColumn]>,
    ) -> Result<QueryCancellation, ConnectionError> {
        let cancel_id = self.send_cancel().await?;
        self.drain_cancel(stream, columns, cancel_id, None).await
    }

    async fn drain_cancel(
        &mut self,
        stream: StreamFrames,
        columns: Option<&[DataColumn]>,
        cancel_id: String,
        mut first_reply: Option<Vec<u8>>,
    ) -> Result<QueryCancellation, ConnectionError> {
        let codec = self.codec;
        let mut frames = CancelStreamFrames {
            stream,
            cancel: CancelReply::new(cancel_id),
            late_columns: None,
            target: None,
        };
        loop {
            let reply = match first_reply.take() {
                Some(reply) => reply,
                None => self.receive_reply(MAX_FRAME_LIMIT).await?,
            };
            let (next, fragmented) = accept_data_reply(
                &self.guard.process.runtime,
                frames,
                move |frames, bytes, target_id| frames.accept(codec, bytes, target_id),
                reply,
                &self.request_id,
            )
            .await?;
            frames = next;
            if let Some((payload, width)) = fragmented {
                self.decode_fragmented_row(payload, width).await?;
            }
            if frames.cancel.acknowledged
                && let Some(target) = frames.target
            {
                self.complete();
                return target.map_err(|mut error| {
                    error.columns = frames.late_columns.or_else(|| columns.map(<[_]>::to_vec));
                    ConnectionError::DataRequest(error)
                });
            }
        }
    }

    async fn decode_fragmented_row(
        &self,
        payload: Vec<u8>,
        width: usize,
    ) -> Result<Vec<DataValue>, ConnectionError> {
        // Decoding work depends on the assembled payload, not the marker frame.
        let codec = self.codec;
        let (_, row) = accept_data_reply(
            &self.guard.process.runtime,
            width,
            move |width, bytes, _| match codec {
                Codec::Json1 => data::decode_row(bytes, *width),
                Codec::G2Bin1 => crate::g2_rows::decode_row(bytes, *width),
            },
            payload,
            &self.request_id,
        )
        .await?;
        Ok(row)
    }

    async fn receive_stream(
        &mut self,
        frames: StreamFrames,
    ) -> Result<(StreamFrames, StreamFrame, usize), ConnectionError> {
        let reply = self.receive_reply(MAX_FRAME_LIMIT).await?;
        self.decode_stream_frame(frames, reply).await
    }

    async fn receive_until(
        &mut self,
        deadline: Instant,
        max_reply_bytes: u32,
    ) -> Result<(Vec<u8>, Option<String>), ConnectionError> {
        let process = &mut self.guard.process;
        let mut read = pin!(read_data_reply(
            &mut process.stdout,
            self.limit.min(max_reply_bytes)
        ));
        match timeout_at(deadline, read.as_mut()).await {
            Ok(reply) => Ok((reply?, None)),
            Err(_) => {
                // Continue the original read after writing to the other pipe.
                // The reader may already own part of the prefix or payload.
                let cancel_id = send_data_cancel(
                    &mut process.stdin,
                    self.last_request,
                    self.codec,
                    &self.request_id,
                    self.limit,
                )
                .await?;
                Ok((read.await?, Some(cancel_id)))
            }
        }
    }

    async fn receive_with_cancel(
        &mut self,
        deadline: Option<Instant>,
        max_reply_bytes: u32,
        cancel: &mut Option<CancelReply>,
    ) -> Result<Vec<u8>, ConnectionError> {
        if cancel.is_none()
            && let Some(deadline) = deadline
        {
            if Instant::now() >= deadline {
                *cancel = Some(CancelReply::new(self.send_cancel().await?));
            } else {
                let (reply, cancel_id) = self.receive_until(deadline, max_reply_bytes).await?;
                *cancel = cancel_id.map(CancelReply::new);
                return Ok(reply);
            }
        }
        self.receive_reply(max_reply_bytes).await
    }

    async fn send_cancel(&mut self) -> Result<String, ConnectionError> {
        send_data_cancel(
            &mut self.guard.process.stdin,
            self.last_request,
            self.codec,
            &self.request_id,
            self.limit,
        )
        .await
    }

    async fn decode_stream_frame(
        &self,
        frames: StreamFrames,
        reply: Vec<u8>,
    ) -> Result<(StreamFrames, StreamFrame, usize), ConnectionError> {
        let codec = self.codec;
        let bytes = reply.len();
        let (frames, decoded) = accept_data_reply(
            &self.guard.process.runtime,
            frames,
            move |frames, reply, id| match codec {
                Codec::Json1 => frames.accept(reply, id),
                Codec::G2Bin1 => frames.accept_g2(reply, id),
            },
            reply,
            &self.request_id,
        )
        .await?;
        Ok((frames, decoded, bytes))
    }

    async fn send(&mut self, request: Vec<u8>) -> Result<(), ConnectionError> {
        send_data_frame(&mut self.guard.process.stdin, request, self.limit).await
    }

    async fn refund(&mut self, bytes: usize) -> Result<(), ConnectionError> {
        self.refund_to(self.target, bytes).await
    }

    async fn refund_to(&mut self, target: u64, bytes: usize) -> Result<(), ConnectionError> {
        let id = next_request_id(*self.last_request)?;
        let frame = match self.codec {
            Codec::Json1 => data::encode_credit(id, target, bytes),
            Codec::G2Bin1 => g2_request::credit(id, target, bytes, self.limit)
                .map_err(ConnectionError::DataEncode)?,
        };
        *self.last_request = id;
        self.send(frame).await
    }

    async fn receive_reply(&mut self, max_reply_bytes: u32) -> Result<Vec<u8>, ConnectionError> {
        read_data_reply(
            &mut self.guard.process.stdout,
            self.limit.min(max_reply_bytes),
        )
        .await
    }

    fn complete(&mut self) {
        self.guard.completed = true;
    }
}

async fn send_data_cancel(
    stdin: &mut Option<ChildStdin>,
    last_request: &mut u64,
    codec: Codec,
    target: &str,
    limit: u32,
) -> Result<String, ConnectionError> {
    let id = next_request_id(*last_request)?;
    let cancel_id = id.to_string();
    let request = match codec {
        Codec::Json1 => data::encode_cancel(id, target),
        Codec::G2Bin1 => g2_request::string_control(&cancel_id, "cancel", "target", target, limit)
            .map_err(ConnectionError::DataEncode)?,
    };
    *last_request = id;
    send_data_frame(stdin, request, limit).await?;
    Ok(cancel_id)
}

async fn send_data_frame(
    stdin: &mut Option<ChildStdin>,
    request: Vec<u8>,
    limit: u32,
) -> Result<(), ConnectionError> {
    let writer = stdin.as_mut().ok_or(ConnectionError::TransportClosed)?;
    write_frame(writer, &request, limit)
        .await
        .map_err(ConnectionError::DataFrame)?;
    drop(request);
    writer
        .flush()
        .await
        .map_err(|err| ConnectionError::DataFrame(err.into()))
}

async fn read_data_reply(
    stdout: &mut Option<ChildStdout>,
    limit: u32,
) -> Result<Vec<u8>, ConnectionError> {
    let reader = stdout.as_mut().ok_or(ConnectionError::TransportClosed)?;
    read_frame_at_most(reader, limit)
        .await
        .map_err(ConnectionError::DataFrame)?
        .ok_or(ConnectionError::MissingDataReply)
}

async fn accept_data_reply<S, T>(
    runtime: &Handle,
    mut parser: S,
    accept: impl FnOnce(&mut S, &[u8], &str) -> Result<T, ConnectionError> + Send + 'static,
    reply: Vec<u8>,
    request_id: &str,
) -> Result<(S, T), ConnectionError>
where
    S: Send + 'static,
    T: Send + 'static,
{
    if reply.len() <= BLOCKING_DATA_DECODE_BYTES {
        let decoded = accept(&mut parser, &reply, request_id)?;
        return Ok((parser, decoded));
    }

    // The task owns the frame and decoder state. If the exchange is dropped,
    // its guard closes stdin while the task finishes independently of the pipes.
    let request_id = request_id.to_owned();
    runtime
        .spawn_blocking(move || {
            let decoded = accept(&mut parser, &reply, &request_id)?;
            Ok((parser, decoded))
        })
        .await
        .map_err(ConnectionError::DataDecodeTask)?
}

struct PendingCleanup {
    // Dropping this sender gives the worker the EOF shutdown path, even if
    // no caller is waiting for the result.
    stop: Option<watch::Sender<()>>,
    runtime: Handle,
    task: CleanupTask,
}

type CleanupTask = JoinHandle<Result<CleanupResult, ConnectionError>>;

enum CleanupSource {
    Ready(CleanupResult),
    Pending(CleanupTask),
}

struct CleanupResult {
    process: Process,
    last_request: u64,
    outcome: Result<(), ConnectionError>,
}

enum CleanupAction {
    Rollback(String),
    CancelStream {
        request: DataRequestId,
        frames: Box<StreamFrames>,
    },
    CancelParallelReads(parallel::ParallelSlots),
}

struct Process {
    runtime: Handle,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    waiting: Option<JoinHandle<io::Result<ExitStatus>>>,
    finishing: Option<FinishTask>,
}

type FinishTask = JoinHandle<Result<ExitStatus, ConnectionError>>;

impl Process {
    #[cfg(any(unix, windows))]
    fn own(mut child: Child, runtime: Handle) -> Self {
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take().map(|pipe| runtime.spawn(discard(pipe)));
        let waiting = runtime.spawn(async move {
            let result = child.wait().await;
            if let Some(stderr) = stderr {
                stderr.abort();
            }
            result
        });
        Self {
            runtime,
            stdin,
            stdout,
            waiting: Some(waiting),
            finishing: None,
        }
    }

    fn is_open(&self) -> bool {
        self.stdin.is_some() && self.stdout.is_some()
    }

    async fn cleanup(
        &mut self,
        action: CleanupAction,
        codec: Codec,
        limit: u32,
        last_request: &mut u64,
    ) -> Result<(), ConnectionError> {
        match action {
            CleanupAction::Rollback(tx) => {
                let id = next_request_id(*last_request)?;
                *last_request = id;
                self.rollback(codec, id, limit, &tx).await
            }
            CleanupAction::CancelStream { request, frames } => {
                let mut exchange = DataExchange::new(self, last_request, request, limit, codec);
                let outcome = exchange.cancel_stream(*frames, None).await;
                if exchange.guard.completed {
                    // A scoped query error still leaves a fully drained exchange.
                    return Ok(());
                }
                outcome.map(|_| ())
            }
            CleanupAction::CancelParallelReads(slots) => {
                parallel::cancel_remaining(self, last_request, codec, limit, slots).await
            }
        }
    }

    async fn rollback(
        &mut self,
        codec: Codec,
        id: u64,
        limit: u32,
        tx: &str,
    ) -> Result<(), ConnectionError> {
        let id = id.to_string();
        let request = TransactionRequest::Rollback(tx);
        let frame = transaction_wire::encode_for(codec, &id, request)
            .map_err(ConnectionError::ControlEncode)?;
        match self
            .control_exchange(
                &frame,
                limit,
                control::MAX_CONTROL_REPLY_BYTES as u32,
                |reply| transaction_wire::decode_reply_for(codec, &id, reply, request),
                |error| ConnectionError::TransactionRequest(Box::new(error)),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(ConnectionError::TransactionRequest(error))
                if error.failure.code == "TX_CLOSED" =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn control_exchange<T, E>(
        &mut self,
        request: &[u8],
        limit: u32,
        max_reply_bytes: u32,
        decode: impl FnOnce(&[u8]) -> Result<Completion<T, E>, &'static str>,
        request_error: impl FnOnce(E) -> ConnectionError,
    ) -> Result<T, ConnectionError> {
        let mut exchange = Exchange {
            process: self,
            completed: false,
        };
        let (Some(reader), Some(writer)) =
            (&mut exchange.process.stdout, &mut exchange.process.stdin)
        else {
            return Err(ConnectionError::TransportClosed);
        };
        write_frame(writer, request, limit).await?;
        writer.flush().await.map_err(FrameError::Io)?;
        let reply = read_frame_at_most(reader, limit.min(max_reply_bytes))
            .await?
            .ok_or(ConnectionError::MissingControlReply)?;
        match decode(&reply).map_err(ConnectionError::InvalidControlReply)? {
            Completion::End(value) => {
                exchange.completed = true;
                Ok(value)
            }
            Completion::Request(error) => {
                exchange.completed = true;
                Err(request_error(error))
            }
            Completion::Fatal(error) => Err(ConnectionError::FatalRequest(error)),
        }
    }

    fn begin_eof(&mut self) {
        drop(self.stdin.take());
        let Some(waiting) = self.waiting.take() else {
            return;
        };
        let stdout = self.stdout.take();
        self.finishing = Some(self.runtime.spawn(async move {
            let drain = stdout.map(|pipe| tokio::spawn(discard(pipe)));
            let result = waiting.await;
            if let Some(drain) = drain {
                drain.abort();
            }
            result
                .map_err(ConnectionError::WaitTask)?
                .map_err(ConnectionError::WaitIo)
        }));
    }

    fn finish_eof(&mut self) -> Option<FinishTask> {
        self.begin_eof();
        self.finishing.take()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Dropping the task handle detaches it. The reaper keeps waiting.
        drop(self.finish_eof());
    }
}

struct Exchange<'a> {
    process: &'a mut Process,
    completed: bool,
}

impl Drop for Exchange<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.process.begin_eof();
        }
    }
}

async fn discard(mut pipe: impl AsyncRead + Unpin) {
    let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
}
