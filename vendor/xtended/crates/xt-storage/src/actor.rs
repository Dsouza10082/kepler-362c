//! One actor per database file (SPEC §10.2.5): exclusive owner of the bridge
//! `Connection`, bounded priority lanes, `oneshot` replies, and the reopen
//! loop of spec-mãe §9.1 (`recovering`, then `unavailable` after the backoff).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tacdb::hello::Codec;
use tacdb::launch::{LaunchOptions, Sha256};
use tacdb::{Connection, ConnectionError, ConnectionOptions, DataParams, DataValue, Transaction};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use xt_domain::ids::{AgentId, IdSource, SystemIds};

use crate::config::BridgeConfig;
use crate::error::{ErrorKind, STORAGE_KEY_CONFLICT, StorageError, from_sdk};
use crate::knowledge::required_block_keys;
use crate::open::{Health, Integrity, ReopenPolicy, StorageStatus};
use crate::queries::{self, Access, Query};
use crate::schema::{self, Role};

/// Capacity of each lane.
const LANE_CAPACITY: usize = 64;
/// A text or bytes parameter whose JSON encoding is larger than this travels
/// in fragments (decision 11).
const FRAGMENT_THRESHOLD: usize = 16 * 1024;
/// Budget of the JSON encoding of everything that stays inline in the request
/// frame (query text and inline parameters). `connect` opens with
/// `ConnectionOptions::data_pilot`, whose hello offers `DEFAULT_FRAME_LIMIT`
/// (256 KiB), and the SDK refuses a bridge that does not echo it, so every
/// request frame is bounded by 256 KiB (SPEC §10.4.2). The SDK writes the
/// whole operation (envelope, `request_id`, `tx`, `initial_credit`, the
/// `{"k":…,"v":{"t":…,"v":…}}` wrapper of each parameter and the
/// `{"t":"stream","id":…}` markers of the fragmented ones) into that frame and
/// fails with `DataEncode` when it does not fit. Half of the frame leaves far
/// more than that overhead, which `inline_cost` estimates generously anyway.
const INLINE_BUDGET: usize = tacdb::framing::DEFAULT_FRAME_LIMIT as usize / 2;

pub(crate) type Row = Vec<DataValue>;
pub(crate) type JobFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, StorageError>> + Send + 'a>>;

/// Priority lanes, highest first (SPEC §10.2.5). Each handle maps its operations onto them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    Control,
    High,
    Normal,
    Low,
}

/// A key blocked after a duplicate or a digest conflict (spec-mãe §11.4).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BlockedKey {
    pub key: String,
    pub reason: String,
}

/// Blocked keys of one database. Only the affected key or operation is refused;
/// the database health is not touched.
#[derive(Debug, Default)]
pub(crate) struct Blocked {
    role: Option<Role>,
    keys: BTreeMap<String, String>,
    /// First blocks not yet written as :Failure (decision 17).
    audit: Vec<(String, String)>,
    /// Knowledge actor only: flips knowledge_integrity to Degraded on a REQUIRED_ITEMS key.
    integrity: Option<Arc<watch::Sender<StorageStatus>>>,
}

impl Blocked {
    pub(crate) fn check(&self, key: &str) -> Result<(), StorageError> {
        match self.keys.get(key) {
            Some(reason) => Err(StorageError::key_conflict(
                key,
                format!("blocked: {reason}"),
            )),
            None => Ok(()),
        }
    }

    /// Blocks `key`, emits the `storage_key_conflict` diagnostic and returns the error for the caller.
    /// The first block of a key is queued for the `:Failure` audit (decision 17) and, on the
    /// knowledge actor, a `REQUIRED_ITEMS` key degrades `knowledge_integrity` (decision 18).
    pub(crate) fn block(&mut self, key: &str, reason: impl Into<String>) -> StorageError {
        let reason = reason.into();
        tracing::error!(
            diagnostic = STORAGE_KEY_CONFLICT,
            role = self.role.map(Role::as_str).unwrap_or("unknown"),
            key,
            reason = %reason,
            "storage key conflict: key blocked"
        );
        if self.keys.insert(key.to_owned(), reason.clone()).is_none() {
            self.audit.push((key.to_owned(), reason.clone()));
            if let Some(status) = &self.integrity
                && required_block_keys().iter().any(|required| required == key)
            {
                status.send_if_modified(|status| {
                    let changed = status.knowledge_integrity != Integrity::Degraded;
                    status.knowledge_integrity = Integrity::Degraded;
                    changed
                });
            }
        }
        StorageError::key_conflict(key, reason)
    }

    pub(crate) fn list(&self) -> Vec<BlockedKey> {
        self.keys
            .iter()
            .map(|(key, reason)| BlockedKey {
                key: key.clone(),
                reason: reason.clone(),
            })
            .collect()
    }
}

/// State owned by an actor task.
pub(crate) struct Cx {
    conn: Option<Connection>,
    blocked: Blocked,
    lost: Option<String>,
}

impl Cx {
    /// The connection and the blocked keys, borrowed together.
    pub(crate) fn parts(&mut self) -> Result<(&mut Connection, &mut Blocked), StorageError> {
        match self.conn.as_mut() {
            Some(conn) => Ok((conn, &mut self.blocked)),
            None => Err(StorageError::new(
                ErrorKind::Unavailable,
                "bridge is reopening",
            )),
        }
    }

    pub(crate) fn blocked(&self) -> &Blocked {
        &self.blocked
    }

    /// The blocked keys alone: usable while the bridge reopens.
    pub(crate) fn blocked_mut(&mut self) -> &mut Blocked {
        &mut self.blocked
    }
}

tokio::task_local! {
    /// Set by the actor around each job. A commit or rollback that could not
    /// end its transaction records here that the bridge is lost: the SDK
    /// starts EOF when an active `Transaction` is dropped, so the connection
    /// is gone even though the error returned to the caller is not
    /// `loses_handle()` (a retryable commit stays `Contention`, decision 7).
    static ABANDONED: RefCell<Option<String>>;
}

/// Records that the current job left the connection unusable; the actor
/// reopens the bridge after the job, and every job sent meanwhile fails with
/// `Unavailable`. Outside an actor job there is no scope and this is a no-op:
/// `init`, the checks of `open`, and the schema check that `reopen` runs from
/// `reconnect` between jobs. There the next use of that connection fails with
/// a lost-handle error by itself (inside an actor, that error reopens again).
fn abandon(reason: String) {
    let _ = ABANDONED.try_with(|cell| {
        cell.borrow_mut().get_or_insert(reason);
    });
}

trait Job: Send {
    fn run<'a>(self: Box<Self>, cx: &'a mut Cx) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
    fn fail(self: Box<Self>, error: StorageError);
}

struct Call<T, F> {
    f: F,
    reply: oneshot::Sender<Result<T, StorageError>>,
}

impl<T, F> Job for Call<T, F>
where
    T: Send + 'static,
    F: for<'a> FnOnce(&'a mut Cx) -> JobFuture<'a, T> + Send + 'static,
{
    fn run<'a>(self: Box<Self>, cx: &'a mut Cx) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        let Call { f, reply } = *self;
        Box::pin(async move {
            let (result, abandoned) = ABANDONED
                .scope(RefCell::new(None), async {
                    let result = f(&mut *cx).await;
                    let lost = ABANDONED.with(|cell| cell.borrow().is_some())
                        || result.as_ref().is_err_and(StorageError::loses_handle);
                    if !lost {
                        write_failures(&mut *cx).await;
                    }
                    (result, ABANDONED.with(|cell| cell.borrow_mut().take()))
                })
                .await;
            if let Some(reason) = abandoned {
                cx.lost = Some(reason);
            } else if let Err(error) = &result
                && error.loses_handle()
            {
                cx.lost = Some(error.message.clone());
            }
            let _ = reply.send(result);
        })
    }

    fn fail(self: Box<Self>, error: StorageError) {
        let _ = self.reply.send(Err(error));
    }
}

/// Writes the pending `:Failure` audit records (decision 17) in their own transaction,
/// after a job and inside its `ABANDONED` scope. The error never replaces the job's
/// result; what it does to the queue and to the bridge is `settle_audit`.
async fn write_failures(cx: &mut Cx) {
    let Cx { conn, blocked, .. } = cx;
    let Some(conn) = conn.as_mut() else {
        return;
    };
    if blocked.audit.is_empty() {
        return;
    }
    let pending = blocked.audit.len();
    let written = async {
        let mut tx = begin_write(conn).await?;
        let result = async {
            for (key, reason) in &blocked.audit {
                let values = params([
                    (
                        "failure_id",
                        text(SystemIds.uuid_v7().hyphenated().to_string()),
                    ),
                    ("kind", text(STORAGE_KEY_CONFLICT)),
                    ("key", text(key.as_str())),
                    ("reason", text(reason.as_str())),
                    ("now", DataValue::Int(now_ms())),
                ]);
                let found = rows(&mut tx, &queries::FAILURE_CREATE, &values).await?;
                expect_one(found.len(), &queries::FAILURE_CREATE)?;
            }
            Ok(())
        }
        .await;
        finish(tx, result, "failure audit").await
    }
    .await;
    settle_audit(blocked, pending, written.map(|_| ()));
}

/// Applies the outcome of a `:Failure` write to the first `pending` entries of the queue.
/// - Written: they leave the queue.
/// - An error that loses the handle (`loses_handle`: `HandleLost` from `begin_write` or the
///   `CREATE`, `Uncertain` from the commit) marks the bridge lost through `ABANDONED`, as the
///   same error of a job does, and the actor reopens it after the job.
/// - `Uncertain`: the commit may have been applied, and nothing tells which. The entries leave
///   the queue anyway: at most one `:Failure` per key is preferred to the risk of two (a lost
///   record only loses the audit; the block and the diagnostic stay).
/// - Any other error keeps them for the next job.
fn settle_audit(blocked: &mut Blocked, pending: usize, written: Result<(), StorageError>) {
    let error = match written {
        Ok(()) => {
            blocked.audit.drain(..pending);
            return;
        }
        Err(error) => error,
    };
    tracing::warn!(
        diagnostic = STORAGE_KEY_CONFLICT,
        %error,
        "failure audit not written"
    );
    if error.kind == ErrorKind::Uncertain {
        blocked.audit.drain(..pending);
    }
    if error.loses_handle() {
        abandon(format!("failure audit: {error}"));
    }
}

enum Msg {
    Job(Box<dyn Job>),
    Close(oneshot::Sender<Result<(), StorageError>>),
}

/// Sending side of the four lanes (cheap clone).
#[derive(Clone)]
pub(crate) struct ActorHandle {
    role: Role,
    control: mpsc::Sender<Msg>,
    high: mpsc::Sender<Msg>,
    normal: mpsc::Sender<Msg>,
    low: mpsc::Sender<Msg>,
}

impl ActorHandle {
    /// Runs `f` on the actor with exclusive access to the connection.
    pub(crate) async fn call<T, F>(&self, lane: Lane, f: F) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a mut Cx) -> JobFuture<'a, T> + Send + 'static,
    {
        let (reply, answer) = oneshot::channel();
        let sender = match lane {
            Lane::Control => &self.control,
            Lane::High => &self.high,
            Lane::Normal => &self.normal,
            Lane::Low => &self.low,
        };
        sender
            .send(Msg::Job(Box::new(Call { f, reply })))
            .await
            .map_err(|_| self.closed())?;
        answer.await.map_err(|_| self.closed())?
    }

    /// Closes the bridge and stops the actor.
    pub(crate) async fn close(&self) -> Result<(), StorageError> {
        let (reply, answer) = oneshot::channel();
        if self.control.send(Msg::Close(reply)).await.is_err() {
            return Ok(());
        }
        answer.await.unwrap_or(Ok(()))
    }

    fn closed(&self) -> StorageError {
        StorageError::new(
            ErrorKind::Unavailable,
            format!("{} actor is closed", self.role.as_str()),
        )
    }
}

/// How an actor reopens its bridge.
pub(crate) struct ActorConfig {
    pub role: Role,
    pub agent: AgentId,
    pub path: PathBuf,
    pub ankd_synonyms_file: Option<PathBuf>,
    pub bridge: BridgeConfig,
    pub reopen: ReopenPolicy,
    pub status: Arc<watch::Sender<StorageStatus>>,
    /// Notified after each successful reopen (the outbox pump reconciles).
    pub reopened: Arc<Notify>,
}

struct Lanes {
    control: mpsc::Receiver<Msg>,
    high: mpsc::Receiver<Msg>,
    normal: mpsc::Receiver<Msg>,
    low: mpsc::Receiver<Msg>,
}

impl Lanes {
    async fn next(&mut self) -> Option<Msg> {
        tokio::select! {
            biased;
            Some(msg) = self.control.recv() => Some(msg),
            Some(msg) = self.high.recv() => Some(msg),
            Some(msg) = self.normal.recv() => Some(msg),
            Some(msg) = self.low.recv() => Some(msg),
            else => None,
        }
    }
}

/// Spawns the actor that owns `conn`.
pub(crate) fn spawn(conn: Connection, config: ActorConfig) -> ActorHandle {
    let (control, control_rx) = mpsc::channel(LANE_CAPACITY);
    let (high, high_rx) = mpsc::channel(LANE_CAPACITY);
    let (normal, normal_rx) = mpsc::channel(LANE_CAPACITY);
    let (low, low_rx) = mpsc::channel(LANE_CAPACITY);
    let handle = ActorHandle {
        role: config.role,
        control,
        high,
        normal,
        low,
    };
    let lanes = Lanes {
        control: control_rx,
        high: high_rx,
        normal: normal_rx,
        low: low_rx,
    };
    let cx = Cx {
        conn: Some(conn),
        blocked: Blocked {
            role: Some(config.role),
            keys: BTreeMap::new(),
            audit: Vec::new(),
            // Only the knowledge actor degrades the integrity (decision 18).
            integrity: (config.role == Role::Knowledge).then(|| config.status.clone()),
        },
        lost: None,
    };
    tokio::spawn(run(cx, config, lanes));
    handle
}

async fn run(mut cx: Cx, config: ActorConfig, mut lanes: Lanes) {
    while let Some(msg) = lanes.next().await {
        match msg {
            Msg::Close(reply) => {
                let closed = close_connection(&mut cx, config.role).await;
                let _ = reply.send(closed);
                return;
            }
            Msg::Job(job) => {
                job.run(&mut cx).await;
                if let Some(reason) = cx.lost.take()
                    && !reconnect(&mut cx, &config, &mut lanes, reason).await
                {
                    return;
                }
            }
        }
    }
    let _ = close_connection(&mut cx, config.role).await;
}

async fn close_connection(cx: &mut Cx, role: Role) -> Result<(), StorageError> {
    match cx.conn.take() {
        Some(conn) => conn
            .close()
            .await
            .map_err(|error| from_sdk(&format!("close {}", role.as_str()), error)),
        None => Ok(()),
    }
}

fn set_health(config: &ActorConfig, health: Health) {
    config.status.send_if_modified(|status| {
        let slot = match config.role {
            Role::Knowledge => &mut status.knowledge,
            Role::Sessions => &mut status.sessions,
        };
        let changed = *slot != health;
        *slot = health;
        changed
    });
}

/// Returns false when a close arrived while reopening.
async fn reconnect(cx: &mut Cx, config: &ActorConfig, lanes: &mut Lanes, reason: String) -> bool {
    let role = config.role.as_str();
    tracing::warn!(role, %reason, "bridge lost; reopening");
    set_health(config, Health::Recovering);
    if let Some(conn) = cx.conn.take() {
        let _ = conn.close().await;
    }
    let mut failures = 0usize;
    loop {
        let delay = Duration::from_millis(config.reopen.delay_ms(failures));
        let wake = tokio::time::Instant::now() + delay;
        loop {
            tokio::select! {
                biased;
                msg = lanes.next() => match msg {
                    None => return false,
                    Some(Msg::Close(reply)) => {
                        let _ = reply.send(Ok(()));
                        return false;
                    }
                    Some(Msg::Job(job)) => job.fail(StorageError::new(
                        ErrorKind::Unavailable,
                        format!("{role} bridge is reopening"),
                    )),
                },
                () = tokio::time::sleep_until(wake) => break,
            }
        }
        match reopen(config).await {
            Ok(conn) => {
                cx.conn = Some(conn);
                set_health(config, Health::Ok);
                tracing::info!(role, failures, "bridge reopened");
                config.reopened.notify_one();
                return true;
            }
            Err(error) => {
                failures += 1;
                tracing::warn!(role, failures, %error, "bridge reopen failed");
                if failures >= config.reopen.backoff_ms.len() {
                    set_health(config, Health::Unavailable);
                }
            }
        }
    }
}

async fn reopen(config: &ActorConfig) -> Result<Connection, StorageError> {
    let mut conn = connect_with_ankd_synonyms(
        &config.bridge,
        &config.path,
        false,
        config.ankd_synonyms_file.as_deref(),
    )
    .await?;
    let checked = async {
        let mut tx = begin_read(&mut conn).await?;
        let record = schema::read(&mut tx).await;
        end_read(tx).await;
        match record? {
            Some(record) => record.check(config.role, &config.agent).map_err(|problem| {
                StorageError::new(ErrorKind::File, format!("schema changed: {problem:?}"))
            }),
            None => Err(StorageError::new(ErrorKind::File, "schema missing")),
        }
    }
    .await;
    match checked {
        Ok(()) => Ok(conn),
        Err(error) => {
            let _ = conn.close().await;
            Err(error)
        }
    }
}

/// Opens a bridge on `path` with `json/1` and `--durability sync`.
pub(crate) async fn connect(
    bridge: &BridgeConfig,
    path: &Path,
    create: bool,
) -> Result<Connection, StorageError> {
    connect_with_ankd_synonyms(bridge, path, create, None).await
}

pub(crate) async fn connect_with_ankd_synonyms(
    bridge: &BridgeConfig,
    path: &Path,
    create: bool,
    ankd_synonyms_file: Option<&Path>,
) -> Result<Connection, StorageError> {
    let sha256 = Sha256::from_hex(&bridge.sha256_hex).map_err(|error| {
        StorageError::with_code(ErrorKind::Unavailable, "BRIDGE_CHECKSUM", error.to_string())
    })?;
    let mut launch = LaunchOptions::new(path, &bridge.binary, sha256);
    let create = if create {
        "--create=true"
    } else {
        "--create=false"
    };
    launch.bridge_args = vec![create.into(), "--durability".into(), "sync".into()];
    if let Some(value) = std::env::var_os("XT_TACDB_CACHE_MIB") {
        let bytes = page_cache_bytes(&value)?;
        launch
            .bridge_args
            .push(format!("--cache-bytes={bytes}").into());
    }
    if let Some(file) = ankd_synonyms_file {
        launch.bridge_args.push("--ankd-synonyms-file".into());
        launch.bridge_args.push(file.as_os_str().to_owned());
    }
    let conn = Connection::open(ConnectionOptions::data_pilot(launch))
        .await
        .map_err(|error| from_sdk(&format!("open {}", path.display()), error))?;
    if conn.negotiated().codec != Codec::Json1 {
        let codec = conn.negotiated().codec;
        let _ = conn.close().await;
        return Err(StorageError::with_code(
            ErrorKind::Unavailable,
            "profile",
            format!("bridge negotiated {codec:?}, json/1 required"),
        ));
    }
    Ok(conn)
}

// An unset override keeps compatibility with bridges predating --cache-bytes.
fn page_cache_bytes(value: &std::ffi::OsStr) -> Result<u64, StorageError> {
    value
        .to_str()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|mib| (1..=64).contains(mib))
        .map(|mib| mib << 20)
        .ok_or_else(|| {
            StorageError::new(
                ErrorKind::Validation,
                "XT_TACDB_CACHE_MIB must be an integer from 1 to 64",
            )
        })
}

// ---------------------------------------------------------------------------
// Maintenance and diagnostics shared by both handles

pub(crate) async fn backup(
    actor: &ActorHandle,
    out: &Path,
) -> Result<tacdb::BackupSummary, StorageError> {
    let out: PathBuf = out.to_path_buf();
    actor
        .call(Lane::Low, move |cx| {
            Box::pin(async move {
                let (conn, _) = cx.parts()?;
                conn.backup(&out)
                    .await
                    .map_err(|error| from_sdk(&format!("backup {}", out.display()), error))
            })
        })
        .await
}

pub(crate) async fn blocked_keys(actor: &ActorHandle) -> Result<Vec<BlockedKey>, StorageError> {
    actor
        .call(Lane::Control, move |cx| {
            Box::pin(async move { Ok(cx.blocked().list()) })
        })
        .await
}

// ---------------------------------------------------------------------------
// Transactions and catalog execution

pub(crate) async fn begin_read(conn: &mut Connection) -> Result<Transaction<'_>, StorageError> {
    conn.begin_read()
        .await
        .map_err(|error| from_sdk("begin read", error))
}

/// A read transaction on a durable snapshot (desenho 03b §4): every statement of it
/// reports `DataStats.durable == true` and the same `DataStats.snapshot`.
pub(crate) async fn begin_read_durable(
    conn: &mut Connection,
) -> Result<Transaction<'_>, StorageError> {
    conn.begin_read_durable()
        .await
        .map_err(|error| from_sdk("begin durable read", error))
}

pub(crate) async fn begin_write(conn: &mut Connection) -> Result<Transaction<'_>, StorageError> {
    conn.begin_write()
        .await
        .map_err(|error| from_sdk("begin write", error))
}

/// What a failed commit or rollback left behind, read from the SDK's
/// `Transaction::finish` (it exposes no `is_active`):
/// - only a non-retryable `TransactionRequest` deactivates the guard. If the
///   reply establishes no outcome (not rolled back, no commit id, no token,
///   not `TX_CLOSED`), the SDK also starts EOF and the bridge exits;
/// - a retryable `TransactionRequest` (`COMMIT_QUEUE_FULL`, `WAL_LIMIT`,
///   `BUSY_TIMEOUT`, `TX_IN_USE`…) leaves the guard active and the bridge usable;
/// - `TransactionClosed` means the guard was already inactive;
/// - any other error (transport, framing, encoding) leaves the guard active
///   on a connection that cannot be trusted.
///
/// Dropping an active guard starts EOF, so `StillOpen` must be rolled back
/// and anything that is not `Closed` after that is a lost bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TxEnd {
    /// The transaction is over and the bridge is usable.
    Closed,
    /// The bridge refused the request but kept the transaction: roll it back.
    StillOpen,
    /// The bridge is gone or about to go.
    BridgeLost,
}

pub(crate) fn tx_end(error: &ConnectionError) -> TxEnd {
    match error {
        ConnectionError::TransactionClosed => TxEnd::Closed,
        ConnectionError::TransactionRequest(failure) if failure.failure.retryable => {
            TxEnd::StillOpen
        }
        ConnectionError::TransactionRequest(failure)
            if failure.transaction_rolled_back
                || failure.commit_id.is_some()
                || failure.token.is_some()
                || failure.failure.code == "TX_CLOSED" =>
        {
            TxEnd::Closed
        }
        _ => TxEnd::BridgeLost,
    }
}

/// Rolls `tx` back. A rollback that does not end the transaction in a known
/// way marks the bridge lost, because dropping the guard closes it.
pub(crate) async fn rollback(mut tx: Transaction<'_>, context: &str) {
    if let Err(error) = tx.rollback().await
        && tx_end(&error) != TxEnd::Closed
    {
        abandon(format!(
            "rollback {context} left the transaction open: {error}"
        ));
    }
}

/// Ends a read transaction; errors are irrelevant to the result already read
/// (a rollback that leaves the transaction open marks the bridge lost).
pub(crate) async fn end_read(tx: Transaction<'_>) {
    rollback(tx, "read").await;
}

/// Commits and requires a durable receipt (SPEC §10.8.1). Returns the commit id.
/// A refused commit is rolled back explicitly; when the transaction cannot be
/// ended the bridge is marked lost, and the caller still gets the commit error.
pub(crate) async fn commit(mut tx: Transaction<'_>, context: &str) -> Result<u64, StorageError> {
    let receipt = match tx.commit().await {
        Ok(receipt) => receipt,
        Err(error) => {
            let context = format!("commit {context}");
            let end = tx_end(&error);
            match end {
                TxEnd::Closed => {}
                TxEnd::StillOpen => rollback(tx, &context).await,
                TxEnd::BridgeLost => abandon(format!("{context}: {error}")),
            }
            return Err(commit_error(&context, error, end));
        }
    };
    if !receipt.durable {
        return Err(StorageError {
            kind: ErrorKind::Uncertain,
            code: Some("COMMIT_NOT_DURABLE".to_owned()),
            message: format!("commit {context}: receipt is not durable"),
            commit_token: Some(*receipt.token.as_bytes()),
        });
    }
    Ok(receipt.commit_id)
}

/// The error a refused commit returns, given how the transaction ended. When
/// the bridge is lost (`TxEnd::BridgeLost`) nothing says whether the commit
/// was applied: the outcome is unknown, like `COMMIT_UNKNOWN` (decision 6), so
/// the error is `Uncertain` whatever the code (`IO`, `WRITE_TX_TIMEOUT`…),
/// which keeps its `code` and message. That is `loses_handle()`: the outbox
/// drive stops instead of blocking the entry, and the caller gets
/// `StoreError::Recovering`.
fn commit_error(context: &str, error: ConnectionError, end: TxEnd) -> StorageError {
    let mut refused = from_sdk(context, error);
    if end == TxEnd::BridgeLost {
        refused.kind = ErrorKind::Uncertain;
        refused.message = format!("{} (outcome unknown: the bridge is lost)", refused.message);
    }
    refused
}

/// Commits a write transaction on success, rolls it back on error.
pub(crate) async fn finish<T>(
    tx: Transaction<'_>,
    result: Result<T, StorageError>,
    context: &str,
) -> Result<(T, u64), StorageError> {
    match result {
        Ok(value) => Ok((value, commit(tx, context).await?)),
        Err(error) => Err(abort(tx, error).await),
    }
}

/// Rolls back after an error (unless the handle is lost) and returns the error.
/// The operation already failed, so its error is what the caller gets even when
/// the rollback loses the bridge; `rollback` then marks the bridge lost, and the
/// actor reopens it before the next job (which sees `Unavailable` meanwhile).
pub(crate) async fn abort(tx: Transaction<'_>, error: StorageError) -> StorageError {
    if !error.loses_handle() {
        rollback(tx, "after error").await;
    }
    error
}

/// Runs a catalog query in `tx`: reads stream with fragmented rows, writes go
/// through `exec` with large string parameters fragmented.
pub(crate) async fn rows(
    tx: &mut Transaction<'_>,
    query: &Query,
    params: &DataParams,
) -> Result<Vec<Row>, StorageError> {
    match query.access {
        Access::Read => read_stream(tx, query, params).await,
        Access::Write => {
            let large = large_params(query.text, params);
            let result = if large.is_empty() {
                tx.exec(query.text, params).await
            } else {
                tx.exec_with_fragmented_params(query.text, params, &large)
                    .await
            };
            let result = result.map_err(|error| from_sdk(query.name, error))?;
            if !result.stats.complete {
                return Err(StorageError::new(
                    ErrorKind::Budget,
                    format!("{}: incomplete write", query.name),
                ));
            }
            Ok(result.rows)
        }
    }
}

/// Like `rows` for a Read query, plus the `snapshot` and `durable` of its DataStats.
pub(crate) async fn rows_with_snapshot(
    tx: &mut Transaction<'_>,
    query: &Query,
    params: &DataParams,
) -> Result<(Vec<Row>, u64, bool), StorageError> {
    if query.access != Access::Read {
        return Err(StorageError::new(
            ErrorKind::CatalogBug,
            format!("{}: a snapshot is read only by a Read query", query.name),
        ));
    }
    let (rows, stats) = read_stream_stats(tx, query, params).await?;
    Ok((rows, stats.snapshot, stats.durable))
}

/// Reads through `query_stream_with_fragments` whatever the declared access
/// (the harness uses it to send a write through the read path).
pub(crate) async fn read_stream(
    tx: &mut Transaction<'_>,
    query: &Query,
    params: &DataParams,
) -> Result<Vec<Row>, StorageError> {
    Ok(read_stream_stats(tx, query, params).await?.0)
}

/// `read_stream` with the DataStats of the read.
async fn read_stream_stats(
    tx: &mut Transaction<'_>,
    query: &Query,
    params: &DataParams,
) -> Result<(Vec<Row>, tacdb::DataStats), StorageError> {
    let large = large_params(query.text, params);
    let stream = if large.is_empty() {
        tx.query_stream_with_fragments(query.text, params).await
    } else {
        tx.query_stream_with_fragmented_params(query.text, params, &large)
            .await
    };
    let mut stream = stream.map_err(|error| from_sdk(query.name, error))?;
    let mut out = Vec::new();
    while let Some(row) = stream
        .next_row()
        .await
        .map_err(|error| from_sdk(query.name, error))?
    {
        out.push(row);
    }
    let stats = stream
        .finish()
        .await
        .map_err(|error| from_sdk(query.name, error))?;
    if !stats.complete {
        return Err(StorageError::new(
            ErrorKind::Budget,
            format!("{}: incomplete read", query.name),
        ));
    }
    Ok((out, stats))
}

#[cfg(feature = "harness")]
/// Runs a read query and returns its `examined` statistic (tests of SPEC §10.5.4).
pub(crate) async fn examined(
    tx: &mut Transaction<'_>,
    query: &Query,
    params: &DataParams,
) -> Result<u64, StorageError> {
    let result = tx
        .query_with_fragmented_params(query.text, params, &large_params(query.text, params))
        .await
        .map_err(|error| from_sdk(query.name, error))?;
    Ok(result.stats.examined)
}

/// Length of `text` as a JSON string in a request frame: serde_json escapes
/// plus the `\u2028`/`\u2029` escapes the SDK adds (LTX1).
fn json_string_len(text: &str) -> usize {
    2 + text
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            '\u{0}'..='\u{1f}' | '\u{2028}' | '\u{2029}' => 6,
            other => other.len_utf8(),
        })
        .sum::<usize>()
}

/// Upper bound of the JSON encoding of one parameter value.
fn encoded_len(value: &DataValue) -> usize {
    match value {
        DataValue::String(text) => json_string_len(text),
        DataValue::Bytes(bytes) => bytes.len().div_ceil(3) * 4 + 2,
        DataValue::Vector(vector) => vector.len() * 19 + 2,
        DataValue::List(items) => items.iter().map(|item| encoded_len(item) + 32).sum(),
        DataValue::Map(entries) => entries
            .iter()
            .map(|(key, item)| json_string_len(key) + encoded_len(item) + 48)
            .sum(),
        _ => 32,
    }
}

/// Upper bound of what one inline parameter adds to the frame:
/// `{"k":<name>,"v":{"t":"string","v":<value>}},`.
fn inline_cost(name: &str, value: &DataValue) -> usize {
    json_string_len(name) + encoded_len(value) + 48
}

/// The parameters sent as fragments: every text or bytes value whose JSON
/// encoding passes `FRAGMENT_THRESHOLD`, then the largest of the others until
/// the inline part of the request fits `INLINE_BUDGET`.
fn large_params<'a>(text: &str, params: &'a DataParams) -> Vec<&'a str> {
    let fragmentable =
        |value: &DataValue| matches!(value, DataValue::String(_) | DataValue::Bytes(_));
    let mut large = Vec::new();
    let mut inline = Vec::new();
    let mut inline_total = json_string_len(text);
    for (name, value) in params {
        let cost = inline_cost(name, value);
        if fragmentable(value) && encoded_len(value) > FRAGMENT_THRESHOLD {
            // The stream marker that replaces the value.
            inline_total += json_string_len(name) + 48;
            large.push(name.as_str());
        } else {
            inline_total += cost;
            if fragmentable(value) {
                inline.push((cost, name.as_str()));
            }
        }
    }
    inline.sort_unstable_by(|a, b| b.cmp(a));
    for (cost, name) in inline {
        if inline_total <= INLINE_BUDGET {
            break;
        }
        inline_total = inline_total - cost + json_string_len(name) + 48;
        large.push(name);
    }
    large
}

/// The bridge error code of an SDK error, if any.
pub(crate) fn sdk_code(error: &ConnectionError) -> Option<&str> {
    match error {
        ConnectionError::DataRequest(failure) => Some(failure.failure.code.as_str()),
        ConnectionError::TransactionRequest(failure) => Some(failure.failure.code.as_str()),
        ConnectionError::Request(failure) | ConnectionError::FatalRequest(failure) => {
            Some(failure.code.as_str())
        }
        _ => None,
    }
}

/// Cardinality check of a write that must touch exactly one node.
pub(crate) fn expect_one(count: usize, query: &Query) -> Result<(), StorageError> {
    if count == 1 {
        Ok(())
    } else {
        Err(StorageError::new(
            ErrorKind::Data,
            format!("{}: expected 1 row, got {count}", query.name),
        ))
    }
}

// ---------------------------------------------------------------------------
// Row decoding

fn bad_row(field: &str, expected: &str) -> StorageError {
    StorageError::new(ErrorKind::Data, format!("{field} is not {expected}"))
}

pub(crate) fn text_of(value: &DataValue, field: &str) -> Result<String, StorageError> {
    match value {
        DataValue::String(text) => Ok(text.clone()),
        _ => Err(bad_row(field, "a string")),
    }
}

pub(crate) fn opt_text_of(value: &DataValue, field: &str) -> Result<Option<String>, StorageError> {
    match value {
        DataValue::Null => Ok(None),
        other => text_of(other, field).map(Some),
    }
}

pub(crate) fn int_of(value: &DataValue, field: &str) -> Result<i64, StorageError> {
    match value {
        DataValue::Int(number) => Ok(*number),
        _ => Err(bad_row(field, "an integer")),
    }
}

pub(crate) fn uint_of(value: &DataValue, field: &str) -> Result<u64, StorageError> {
    u64::try_from(int_of(value, field)?).map_err(|_| bad_row(field, "non-negative"))
}

pub(crate) fn int_param(value: u64, field: &str) -> Result<DataValue, StorageError> {
    i64::try_from(value)
        .map(DataValue::Int)
        .map_err(|_| StorageError::new(ErrorKind::Validation, format!("{field} does not fit i64")))
}

pub(crate) fn text(value: impl Into<String>) -> DataValue {
    DataValue::String(value.into())
}

pub(crate) fn params<const N: usize>(entries: [(&str, DataValue); N]) -> DataParams {
    entries
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// Milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}
