//! The sessions actor's operations (index §4.10) and its `SessionStore`.

use std::path::Path;
use std::sync::Arc;

use tacdb::{DataValue, Transaction};
use tokio::sync::Notify;
use xt_domain::event::{Phase, SessionEvent};
use xt_domain::ids::{AgentId, EventId, MessageId, OpId, SessionId};
use xt_domain::ports::{
    Admitted, BoxFut, CommitReceipt, InboxAdmission, NewEvent, NewSession, OutboxEntry,
    PendingInbox, SessionRecord, SessionStore, StoreError, StoredEvent, TransitionBatch,
};
use xt_domain::uk::{join, rev20};

use crate::actor::{
    ActorHandle, Blocked, BlockedKey, Lane, Row, abort, begin_read, begin_read_durable,
    begin_write, end_read, expect_one, finish, int_of, int_param, opt_text_of, params, rollback,
    rows, text, text_of, uint_of,
};
use crate::error::{ErrorKind, StorageError};
use crate::outbox::{FP_AFTER_TX1, KnowledgeMutation};
use crate::queries;

/// `schema_version` of each stored `:SessionEvent` payload.
pub const EVENT_SCHEMA_VERSION: i64 = 1;
const STATE_PENDING: &str = "pending";
const STATE_CONSUMED: &str = "consumed";
const STATE_APPLIED: &str = "applied";

/// Handle of the sessions actor (cheap clone).
#[derive(Clone)]
pub struct SessionsHandle {
    actor: ActorHandle,
    /// Wakes the outbox pump after tx1.
    outbox: Arc<Notify>,
}

pub struct SavedSession {
    pub session_id: SessionId,
    pub phase: Phase,
    pub created_at_ms: i64,
    pub first_message: Option<String>,
}

pub struct SavedSessionsPage {
    pub sessions: Vec<SavedSession>,
    pub next_before: Option<SessionId>,
}

fn session_key(session: SessionId) -> String {
    format!("session:{session}")
}

fn invalid(error: impl std::fmt::Display) -> StorageError {
    StorageError::new(ErrorKind::Validation, error.to_string())
}

fn data(error: impl std::fmt::Display) -> StorageError {
    StorageError::new(ErrorKind::Data, error.to_string())
}

impl SessionsHandle {
    pub(crate) fn new(actor: ActorHandle, outbox: Arc<Notify>) -> Self {
        Self { actor, outbox }
    }

    pub(crate) fn actor(&self) -> &ActorHandle {
        &self.actor
    }

    pub async fn backup(&self, out: &Path) -> Result<tacdb::BackupSummary, StorageError> {
        crate::actor::backup(&self.actor, out).await
    }

    /// Browse all phases with a stable descending cursor, including terminal sessions.
    pub async fn saved_sessions(
        &self,
        agent: &AgentId,
        before: Option<SessionId>,
        limit: u16,
    ) -> Result<SavedSessionsPage, StorageError> {
        if !(1..=100).contains(&limit) {
            return Err(invalid("session page limit must be between 1 and 100"));
        }
        let agent_id = agent.to_string();
        // Every stored ID is a lowercase, hyphenated UUID.
        let before = before.map_or_else(|| "~".to_owned(), |id| id.to_string());
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    let mut tx = begin_read(conn).await?;
                    let result = async {
                        let page = rows(
                            &mut tx,
                            &queries::SESSIONS_PAGE,
                            &params([
                                ("agent_id", text(agent_id)),
                                ("before", text(before)),
                                ("limit", DataValue::Int(i64::from(limit) + 1)),
                            ]),
                        )
                        .await?;
                        let mut sessions = Vec::with_capacity(page.len().min(usize::from(limit)));
                        for row in page.iter().take(usize::from(limit)) {
                            let session_id =
                                text_of(&row[0], "session_id")?.parse().map_err(data)?;
                            let phase = Phase::parse(&text_of(&row[1], "phase")?)
                                .ok_or_else(|| data("unrecognized saved session phase"))?;
                            let created_at_ms = int_of(&row[2], "created_at")?;
                            let first_message = if uint_of(&row[3], "inbox_seq")? > 0 {
                                first_session_message(&mut tx, session_id).await?
                            } else {
                                None
                            };
                            sessions.push(SavedSession {
                                session_id,
                                phase,
                                created_at_ms,
                                first_message,
                            });
                        }
                        let next_before = if page.len() > usize::from(limit) {
                            sessions.last().map(|session| session.session_id)
                        } else {
                            None
                        };
                        Ok(SavedSessionsPage {
                            sessions,
                            next_before,
                        })
                    }
                    .await;
                    end_read(tx).await;
                    result
                })
            })
            .await
    }

    /// tx1 without session events (harness, S3/S5 use TransitionBatch).
    pub async fn enqueue_outbox(&self, entry: OutboxEntry) -> Result<u64, StorageError> {
        let commit_id = self
            .actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let (conn, blocked) = cx.parts()?;
                    let mut tx = begin_write(conn).await?;
                    match write_outbox(&mut tx, blocked, &entry).await {
                        Ok(true) => Ok(finish(tx, Ok(()), "enqueue outbox").await?.1),
                        Ok(false) => {
                            rollback(tx, "without changes").await;
                            Ok(0)
                        }
                        Err(error) => Err(abort(tx, error).await),
                    }
                })
            })
            .await?;
        if commit_id != 0 {
            xt_failpoint::hit(FP_AFTER_TX1);
            self.outbox.notify_one();
        }
        Ok(commit_id)
    }

    pub async fn pending_outbox(&self, limit: u32) -> Result<Vec<OutboxEntry>, StorageError> {
        self.pending_outbox_after("", limit).await
    }

    pub(crate) async fn pending_outbox_after(
        &self,
        after: &str,
        limit: u32,
    ) -> Result<Vec<OutboxEntry>, StorageError> {
        let after = after.to_owned();
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    let mut tx = begin_read(conn).await?;
                    let found = rows(
                        &mut tx,
                        &queries::OUTBOX_PENDING,
                        &params([
                            ("after", text(after)),
                            ("limit", DataValue::Int(i64::from(limit))),
                        ]),
                    )
                    .await;
                    end_read(tx).await;
                    found?.iter().map(decode_outbox).collect()
                })
            })
            .await
    }

    pub async fn mark_outbox_applied(
        &self,
        op_id: OpId,
        knowledge_commit_id: u64,
    ) -> Result<(), StorageError> {
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    let mut tx = begin_write(conn).await?;
                    let result = async {
                        let marked = rows(
                            &mut tx,
                            &queries::OUTBOX_MARK_APPLIED,
                            &params([
                                ("op_id", text(op_id.to_string())),
                                ("state", text(STATE_APPLIED)),
                                (
                                    "knowledge_commit_id",
                                    int_param(knowledge_commit_id, "knowledge_commit_id")?,
                                ),
                            ]),
                        )
                        .await?;
                        if !marked.is_empty() {
                            return Ok(true);
                        }
                        let found = rows(
                            &mut tx,
                            &queries::OUTBOX_BY_ID,
                            &params([("op_id", text(op_id.to_string()))]),
                        )
                        .await?;
                        match found.first() {
                            Some(row) if text_of(&row[1], "state")? == STATE_APPLIED => Ok(false),
                            Some(_) => Err(data(format!(
                                "outbox {op_id} is neither pending nor applied"
                            ))),
                            None => Err(StorageError::new(
                                ErrorKind::NotFound,
                                format!("outbox {op_id}"),
                            )),
                        }
                    }
                    .await;
                    match result {
                        Ok(true) => finish(tx, Ok(()), "mark outbox applied").await.map(|_| ()),
                        Ok(false) => {
                            rollback(tx, "without changes").await;
                            Ok(())
                        }
                        Err(error) => Err(abort(tx, error).await),
                    }
                })
            })
            .await
    }

    /// Keys refused after a `storage_key_conflict` (spec-mãe §11.4).
    pub async fn blocked_keys(&self) -> Result<Vec<BlockedKey>, StorageError> {
        crate::actor::blocked_keys(&self.actor).await
    }

    async fn create_session_now(
        &self,
        session: NewSession,
        first: NewEvent,
    ) -> Result<SessionRecord, StorageError> {
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let key = session_key(session.session_id);
                    let (conn, blocked) = cx.parts()?;
                    blocked.check(&key)?;
                    let mut tx = begin_write(conn).await?;
                    let result = async {
                        if session_record(&mut tx, blocked, session.session_id)
                            .await?
                            .is_some()
                        {
                            return Err(StorageError::with_code(
                                ErrorKind::DuplicateKey,
                                "duplicate_key",
                                format!("session {} exists", session.session_id),
                            ));
                        }
                        let created = rows(
                            &mut tx,
                            &queries::SESSION_CREATE,
                            &params([
                                ("session_id", text(session.session_id.to_string())),
                                ("agent_id", text(session.agent_id.as_str())),
                                ("phase", text(Phase::Idle.as_str())),
                                ("last_seq", DataValue::Int(1)),
                                ("inbox_seq", DataValue::Int(0)),
                                ("created_at", DataValue::Int(session.created_at_ms)),
                            ]),
                        )
                        .await?;
                        expect_one(created.len(), &queries::SESSION_CREATE)?;
                        append_event(&mut tx, blocked, session.session_id, 1, &first).await?;
                        Ok(SessionRecord {
                            session_id: session.session_id,
                            agent_id: session.agent_id,
                            phase: Phase::Idle,
                            last_seq: 1,
                            created_at_ms: session.created_at_ms,
                        })
                    }
                    .await;
                    match result {
                        Ok(record) => Ok(finish(tx, Ok(record), "create session").await?.0),
                        Err(error) => Err(abort(tx, error).await),
                    }
                })
            })
            .await
    }

    /// Read the originally admitted text, including after the inbox was consumed.
    pub async fn admitted_text(
        &self,
        session: SessionId,
        idempotency_key: &str,
    ) -> Result<Option<String>, StorageError> {
        if idempotency_key.is_empty() {
            return Err(invalid("idempotency key must not be empty"));
        }
        let session_id = session.to_string();
        let uk = join(&[&session_id, idempotency_key]).map_err(invalid)?;
        let idempotency_key = idempotency_key.to_owned();
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move {
                    let inbox_key = format!("inbox:{uk}");
                    let (conn, blocked) = cx.parts()?;
                    blocked.check(&session_key(session))?;
                    blocked.check(&inbox_key)?;
                    let mut tx = begin_read_durable(conn).await?;
                    let found = rows(
                        &mut tx,
                        &queries::INBOX_TEXT_BY_UK,
                        &params([
                            ("uk", text(uk)),
                            ("session_id", text(session_id)),
                            ("idempotency_key", text(idempotency_key)),
                        ]),
                    )
                    .await;
                    end_read(tx).await;
                    match found?.as_slice() {
                        [] => Ok(None),
                        [row] => Ok(Some(text_of(&row[0], "text")?)),
                        _ => Err(StorageError::key_conflict(
                            &inbox_key,
                            "two inbox entries share uk",
                        )),
                    }
                })
            })
            .await
    }

    async fn admit_now(&self, admission: InboxAdmission) -> Result<Admitted, StorageError> {
        let uk = join(&[
            &admission.session_id.to_string(),
            &admission.idempotency_key,
        ])
        .map_err(invalid)?;
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move {
                    let key = session_key(admission.session_id);
                    let inbox_key = format!("inbox:{uk}");
                    let (conn, blocked) = cx.parts()?;
                    blocked.check(&key)?;
                    blocked.check(&inbox_key)?;
                    let mut tx = begin_write(conn).await?;
                    let result = async {
                        if session_record(&mut tx, blocked, admission.session_id)
                            .await?
                            .is_none()
                        {
                            return Err(StorageError::new(
                                ErrorKind::NotFound,
                                format!("session {}", admission.session_id),
                            ));
                        }
                        let found = rows(
                            &mut tx,
                            &queries::INBOX_BY_UK,
                            &params([("uk", text(uk.as_str()))]),
                        )
                        .await?;
                        match found.as_slice() {
                            [] => {}
                            [row] => {
                                let message_id = text_of(&row[0], "message_id")?
                                    .parse::<MessageId>()
                                    .map_err(data)?;
                                return Ok(Some(message_id));
                            }
                            _ => {
                                return Err(blocked.block(&inbox_key, "two inbox entries share uk"));
                            }
                        }
                        let ordinal = rows(
                            &mut tx,
                            &queries::SESSION_NEXT_ORDINAL,
                            &params([
                                ("session_id", text(admission.session_id.to_string())),
                                ("one", DataValue::Int(1)),
                            ]),
                        )
                        .await?;
                        expect_one(ordinal.len(), &queries::SESSION_NEXT_ORDINAL)?;
                        let ordinal = int_of(&ordinal[0][0], "ordinal")?;
                        let mode = serde_json::to_value(admission.mode).map_err(invalid)?;
                        let created = rows(
                            &mut tx,
                            &queries::INBOX_CREATE,
                            &params([
                                ("uk", text(uk.as_str())),
                                ("session_id", text(admission.session_id.to_string())),
                                ("message_id", text(admission.message_id.to_string())),
                                ("idempotency_key", text(admission.idempotency_key.as_str())),
                                ("mode", text(mode.as_str().unwrap_or_default())),
                                ("text", text(admission.text.as_str())),
                                ("received_at", DataValue::Int(admission.received_at_ms)),
                                ("ordinal", DataValue::Int(ordinal)),
                                ("state", text(STATE_PENDING)),
                            ]),
                        )
                        .await?;
                        expect_one(created.len(), &queries::INBOX_CREATE)?;
                        Ok(None)
                    }
                    .await;
                    match result {
                        Ok(None) => {
                            finish(tx, Ok(()), "admit").await?;
                            Ok(Admitted {
                                message_id: admission.message_id,
                                duplicate: false,
                            })
                        }
                        Ok(Some(message_id)) => {
                            rollback(tx, "without changes").await;
                            Ok(Admitted {
                                message_id,
                                duplicate: true,
                            })
                        }
                        Err(error) => Err(abort(tx, error).await),
                    }
                })
            })
            .await
    }

    async fn pending_inbox_now(
        &self,
        session: SessionId,
        limit: u32,
    ) -> Result<Vec<PendingInbox>, StorageError> {
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let (conn, blocked) = cx.parts()?;
                    blocked.check(&session_key(session))?;
                    let mut tx = begin_read(conn).await?;
                    let found = rows(
                        &mut tx,
                        &queries::INBOX_PENDING,
                        &params([
                            ("session_id", text(session.to_string())),
                            ("limit", DataValue::Int(i64::from(limit))),
                        ]),
                    )
                    .await;
                    end_read(tx).await;
                    found?
                        .iter()
                        .map(|row| {
                            Ok(PendingInbox {
                                message_id: text_of(&row[0], "message_id")?
                                    .parse()
                                    .map_err(data)?,
                                mode: serde_json::from_value(serde_json::Value::String(text_of(
                                    &row[1], "mode",
                                )?))
                                .map_err(data)?,
                                text: text_of(&row[2], "text")?,
                                received_at_ms: int_of(&row[3], "received_at")?,
                            })
                        })
                        .collect()
                })
            })
            .await
    }

    async fn commit_now(&self, batch: TransitionBatch) -> Result<CommitReceipt, StorageError> {
        let has_outbox = !batch.outbox.is_empty();
        let receipt = self
            .actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let (conn, blocked) = cx.parts()?;
                    blocked.check(&session_key(batch.session_id))?;
                    let mut tx = begin_write(conn).await?;
                    let result = write_batch(&mut tx, blocked, &batch).await;
                    match result {
                        Ok(last_seq) => {
                            let (last_seq, commit_id) =
                                finish(tx, Ok(last_seq), "commit transition").await?;
                            Ok(CommitReceipt {
                                commit_id,
                                last_seq,
                            })
                        }
                        Err(error) => Err(abort(tx, error).await),
                    }
                })
            })
            .await?;
        if has_outbox {
            xt_failpoint::hit(FP_AFTER_TX1);
            self.outbox.notify_one();
        }
        Ok(receipt)
    }

    async fn session_now(&self, session: SessionId) -> Result<Option<SessionRecord>, StorageError> {
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let (conn, blocked) = cx.parts()?;
                    blocked.check(&session_key(session))?;
                    let mut tx = begin_read(conn).await?;
                    let record = session_record(&mut tx, blocked, session).await;
                    end_read(tx).await;
                    record
                })
            })
            .await
    }

    async fn events_after_now(
        &self,
        session: SessionId,
        after: u64,
        limit: u32,
    ) -> Result<Vec<StoredEvent>, StorageError> {
        self.actor
            .call(Lane::Low, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    let mut tx = begin_read(conn).await?;
                    let found = async {
                        rows(
                            &mut tx,
                            &queries::EVENTS_AFTER,
                            &params([
                                ("session_id", text(session.to_string())),
                                ("after", int_param(after, "after")?),
                                ("limit", DataValue::Int(i64::from(limit))),
                            ]),
                        )
                        .await
                    }
                    .await;
                    end_read(tx).await;
                    found?
                        .iter()
                        .map(|row| {
                            Ok(StoredEvent {
                                seq: uint_of(&row[0], "seq")?,
                                event_id: text_of(&row[1], "event_id")?
                                    .parse::<EventId>()
                                    .map_err(data)?,
                                occurred_at_ms: int_of(&row[2], "occurred_at")?,
                                event: serde_json::from_str(&text_of(&row[3], "payload")?)
                                    .map_err(data)?,
                            })
                        })
                        .collect()
                })
            })
            .await
    }

    async fn open_sessions_now(&self) -> Result<Vec<SessionRecord>, StorageError> {
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let (conn, blocked) = cx.parts()?;
                    let mut tx = begin_read(conn).await?;
                    let result = async {
                        let busy = rows(
                            &mut tx,
                            &queries::SESSIONS_BUSY,
                            &params([
                                ("idle", text(Phase::Idle.as_str())),
                                ("cancelled", text(Phase::Cancelled.as_str())),
                            ]),
                        )
                        .await?;
                        let waiting =
                            rows(&mut tx, &queries::INBOX_PENDING_SESSIONS, &params([])).await?;
                        let mut ids = std::collections::BTreeSet::new();
                        for row in busy.iter().chain(waiting.iter()) {
                            ids.insert(
                                text_of(&row[0], "session_id")?
                                    .parse::<SessionId>()
                                    .map_err(data)?,
                            );
                        }
                        let mut out = Vec::with_capacity(ids.len());
                        for id in ids {
                            if blocked.check(&session_key(id)).is_err() {
                                continue;
                            }
                            // A duplicate blocks only its session (now in
                            // blocked_keys); recovery goes on with the others.
                            match session_record(&mut tx, blocked, id).await {
                                Ok(Some(record)) => out.push(record),
                                Ok(None) => {}
                                Err(error) if error.kind == ErrorKind::KeyConflict => {}
                                Err(error) => return Err(error),
                            }
                        }
                        Ok(out)
                    }
                    .await;
                    end_read(tx).await;
                    result
                })
            })
            .await
    }
}

async fn first_session_message(
    tx: &mut Transaction<'_>,
    id: SessionId,
) -> Result<Option<String>, StorageError> {
    let rows = rows(
        tx,
        &queries::SESSION_FIRST_MESSAGE,
        &params([
            ("session_id", text(id.to_string())),
            ("event_type", text("message_admitted")),
        ]),
    )
    .await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    match serde_json::from_str::<SessionEvent>(&text_of(&row[0], "payload")?).map_err(data)? {
        SessionEvent::MessageAdmitted { text, .. } => Ok(Some(text)),
        _ => Err(data(
            "stored message admission payload has the wrong event type",
        )),
    }
}

impl SessionStore for SessionsHandle {
    fn create_session(
        &self,
        session: NewSession,
        first: NewEvent,
    ) -> BoxFut<'_, Result<SessionRecord, StoreError>> {
        Box::pin(async move { Ok(self.create_session_now(session, first).await?) })
    }

    fn admit(&self, admission: InboxAdmission) -> BoxFut<'_, Result<Admitted, StoreError>> {
        Box::pin(async move { Ok(self.admit_now(admission).await?) })
    }

    fn pending_inbox(
        &self,
        session_id: SessionId,
        limit: u32,
    ) -> BoxFut<'_, Result<Vec<PendingInbox>, StoreError>> {
        Box::pin(async move { Ok(self.pending_inbox_now(session_id, limit).await?) })
    }

    fn commit(&self, batch: TransitionBatch) -> BoxFut<'_, Result<CommitReceipt, StoreError>> {
        Box::pin(async move { Ok(self.commit_now(batch).await?) })
    }

    fn session(
        &self,
        session_id: SessionId,
    ) -> BoxFut<'_, Result<Option<SessionRecord>, StoreError>> {
        Box::pin(async move { Ok(self.session_now(session_id).await?) })
    }

    fn events_after(
        &self,
        session_id: SessionId,
        after_seq: u64,
        limit: u32,
    ) -> BoxFut<'_, Result<Vec<StoredEvent>, StoreError>> {
        Box::pin(async move { Ok(self.events_after_now(session_id, after_seq, limit).await?) })
    }

    fn open_sessions(&self) -> BoxFut<'_, Result<Vec<SessionRecord>, StoreError>> {
        Box::pin(async move { Ok(self.open_sessions_now().await?) })
    }
}

// ---------------------------------------------------------------------------

fn decode_session(row: &Row) -> Result<SessionRecord, StorageError> {
    let phase = text_of(&row[2], "phase")?;
    Ok(SessionRecord {
        session_id: text_of(&row[0], "session_id")?.parse().map_err(data)?,
        agent_id: AgentId::parse(&text_of(&row[1], "agent_id")?).map_err(data)?,
        phase: Phase::parse(&phase).ok_or_else(|| data(format!("unknown phase {phase:?}")))?,
        last_seq: uint_of(&row[3], "last_seq")?,
        created_at_ms: int_of(&row[4], "created_at")?,
    })
}

async fn session_record(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    session: SessionId,
) -> Result<Option<SessionRecord>, StorageError> {
    let found = rows(
        tx,
        &queries::SESSION_BY_ID,
        &params([("session_id", text(session.to_string()))]),
    )
    .await?;
    match found.as_slice() {
        [] => Ok(None),
        [row] => decode_session(row).map(Some),
        _ => Err(blocked.block(&session_key(session), "two :Session nodes share session_id")),
    }
}

async fn append_event(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    session: SessionId,
    seq: u64,
    event: &NewEvent,
) -> Result<(), StorageError> {
    let uk = join(&[&session.to_string(), &rev20(seq)]).map_err(invalid)?;
    let existing = rows(
        tx,
        &queries::EVENT_BY_UK,
        &params([("uk", text(uk.as_str()))]),
    )
    .await?;
    match existing.len() {
        0 => {}
        1 => {
            return Err(blocked.block(
                &session_key(session),
                format!("event {seq} exists beyond last_seq"),
            ));
        }
        _ => {
            return Err(blocked.block(&session_key(session), format!("two events share uk {uk:?}")));
        }
    }
    let payload = serde_json::to_string(&event.event).map_err(invalid)?;
    let created = rows(
        tx,
        &queries::EVENT_APPEND,
        &params([
            ("session_id", text(session.to_string())),
            ("uk", text(uk)),
            ("seq", int_param(seq, "seq")?),
            ("event_id", text(event.event_id.to_string())),
            ("type", text(event.event.type_name())),
            ("schema_version", DataValue::Int(EVENT_SCHEMA_VERSION)),
            ("payload", text(payload)),
            ("occurred_at", DataValue::Int(event.occurred_at_ms)),
        ]),
    )
    .await?;
    expect_one(created.len(), &queries::EVENT_APPEND)
}

/// The writes of one `TransitionBatch`; returns the new `last_seq`.
async fn write_batch(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    batch: &TransitionBatch,
) -> Result<u64, StorageError> {
    let session = batch.session_id;
    let record = session_record(tx, blocked, session)
        .await?
        .ok_or_else(|| StorageError::new(ErrorKind::NotFound, format!("session {session}")))?;
    if record.last_seq != batch.expected_seq {
        return Err(StorageError::with_code(
            ErrorKind::RevisionConflict,
            "seq_conflict",
            format!(
                "expected_seq {} but last_seq is {}",
                batch.expected_seq, record.last_seq
            ),
        ));
    }
    for message_id in &batch.consumed_inbox {
        let consumed = rows(
            tx,
            &queries::INBOX_CONSUME,
            &params([
                ("session_id", text(session.to_string())),
                ("message_id", text(message_id.to_string())),
                ("state", text(STATE_CONSUMED)),
            ]),
        )
        .await?;
        if consumed.is_empty() {
            let found = rows(
                tx,
                &queries::INBOX_BY_MESSAGE,
                &params([
                    ("session_id", text(session.to_string())),
                    ("message_id", text(message_id.to_string())),
                ]),
            )
            .await?;
            return Err(if found.is_empty() {
                StorageError::new(ErrorKind::NotFound, format!("inbox message {message_id}"))
            } else {
                StorageError::with_code(
                    ErrorKind::RevisionConflict,
                    "inbox_consumed",
                    format!("message {message_id} already consumed"),
                )
            });
        }
    }
    let mut seq = batch.expected_seq;
    for event in &batch.events {
        seq += 1;
        append_event(tx, blocked, session, seq, event).await?;
    }
    if let Some(turn) = &batch.turn {
        write_turn(tx, blocked, turn).await?;
    }
    if let Some(grant) = &batch.grant {
        write_grant(tx, blocked, grant).await?;
    }
    for entry in &batch.outbox {
        write_outbox(tx, blocked, entry).await?;
    }
    let advanced = rows(
        tx,
        &queries::SESSION_ADVANCE,
        &params([
            ("session_id", text(session.to_string())),
            (
                "expected_seq",
                int_param(batch.expected_seq, "expected_seq")?,
            ),
            ("last_seq", int_param(seq, "last_seq")?),
            ("phase", text(batch.phase.as_str())),
        ]),
    )
    .await?;
    expect_one(advanced.len(), &queries::SESSION_ADVANCE)?;
    Ok(seq)
}

fn opt_text(value: &Option<String>) -> DataValue {
    value.as_deref().map_or(DataValue::Null, text)
}

async fn write_turn(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    turn: &xt_domain::ports::TurnRecord,
) -> Result<(), StorageError> {
    let key = format!("turn:{}", turn.turn_id);
    blocked.check(&key)?;
    let found = rows(
        tx,
        &queries::TURN_BY_ID,
        &params([("turn_id", text(turn.turn_id.to_string()))]),
    )
    .await?;
    let (query, final_text, outcome) = match found.as_slice() {
        [] => (
            &queries::TURN_CREATE,
            turn.final_text.clone(),
            turn.outcome.clone(),
        ),
        [row] => (
            &queries::TURN_UPDATE,
            turn.final_text
                .clone()
                .or(opt_text_of(&row[0], "final_text")?),
            turn.outcome.clone().or(opt_text_of(&row[1], "outcome")?),
        ),
        _ => return Err(blocked.block(&key, "two :Turn nodes share turn_id")),
    };
    let written = rows(
        tx,
        query,
        &params([
            ("turn_id", text(turn.turn_id.to_string())),
            ("session_id", text(turn.session_id.to_string())),
            ("user_text", text(turn.user_text.as_str())),
            ("final_text", opt_text(&final_text)),
            (
                "pins",
                DataValue::List(turn.pins.iter().map(|pin| text(pin.as_str())).collect()),
            ),
            ("pins_digest", text(turn.pins_digest.as_str())),
            (
                "knowledge_snapshot",
                int_param(turn.knowledge_snapshot, "knowledge_snapshot")?,
            ),
            (
                "recall_pins",
                DataValue::List(
                    turn.recall_pins
                        .iter()
                        .map(|pin| text(pin.as_str()))
                        .collect(),
                ),
            ),
            // Empty is "", never Null.
            ("recall_digest", text(turn.recall_digest.as_str())),
            ("outcome", opt_text(&outcome)),
        ]),
    )
    .await?;
    expect_one(written.len(), query)
}

async fn write_grant(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    grant: &xt_domain::approval::ApprovalGrant,
) -> Result<(), StorageError> {
    let key = format!("grant:{}", grant.grant_id);
    blocked.check(&key)?;
    let payload = serde_json::to_string(grant).map_err(invalid)?;
    let found = rows(
        tx,
        &queries::GRANT_BY_ID,
        &params([("grant_id", text(grant.grant_id.to_string()))]),
    )
    .await?;
    match found.as_slice() {
        [] => {}
        [row] if text_of(&row[0], "payload")? == payload => return Ok(()),
        [_] => {
            return Err(StorageError::with_code(
                ErrorKind::DuplicateKey,
                "duplicate_key",
                format!("grant {} exists with other content", grant.grant_id),
            ));
        }
        _ => return Err(blocked.block(&key, "two :ApprovalGrant nodes share grant_id")),
    }
    let created = rows(
        tx,
        &queries::GRANT_CREATE,
        &params([
            ("grant_id", text(grant.grant_id.to_string())),
            ("session_id", text(grant.session_id.to_string())),
            ("plan_id", text(grant.plan_id.to_string())),
            (
                "plan_revision",
                DataValue::Int(i64::from(grant.plan_revision)),
            ),
            ("plan_hash", text(grant.plan_hash.as_str())),
            ("payload", text(payload)),
        ]),
    )
    .await?;
    expect_one(created.len(), &queries::GRANT_CREATE)
}

/// tx1 of the bridge. Returns false when the same entry is already queued.
/// An entry whose kind, payload or digest tx2 would refuse is `Validation`,
/// so it never reaches the outbox.
async fn write_outbox(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    entry: &OutboxEntry,
) -> Result<bool, StorageError> {
    KnowledgeMutation::from_entry(entry)?;
    write_outbox_unchecked(tx, blocked, entry).await
}

/// The writes of tx1 without checking the entry (the harness plants bad entries with it).
pub(crate) async fn write_outbox_unchecked(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    entry: &OutboxEntry,
) -> Result<bool, StorageError> {
    let key = format!("outbox:{}", entry.op_id);
    blocked.check(&key)?;
    let found = rows(
        tx,
        &queries::OUTBOX_BY_ID,
        &params([("op_id", text(entry.op_id.to_string()))]),
    )
    .await?;
    match found.as_slice() {
        [] => {}
        [row] if text_of(&row[0], "digest")? == entry.digest => return Ok(false),
        [_] => return Err(blocked.block(&key, "op_id queued with another digest")),
        _ => return Err(blocked.block(&key, "two :KnowledgeOutbox nodes share op_id")),
    }
    let created = rows(
        tx,
        &queries::OUTBOX_CREATE,
        &params([
            ("op_id", text(entry.op_id.to_string())),
            ("kind", text(entry.kind.as_str())),
            ("payload", text(entry.payload_json.as_str())),
            ("digest", text(entry.digest.as_str())),
            ("state", text(STATE_PENDING)),
            ("created_at", DataValue::Int(entry.created_at_ms)),
        ]),
    )
    .await?;
    expect_one(created.len(), &queries::OUTBOX_CREATE)?;
    Ok(true)
}

fn decode_outbox(row: &Row) -> Result<OutboxEntry, StorageError> {
    Ok(OutboxEntry {
        op_id: text_of(&row[0], "op_id")?.parse().map_err(data)?,
        kind: text_of(&row[1], "kind")?,
        payload_json: text_of(&row[2], "payload")?,
        digest: text_of(&row[3], "digest")?,
        created_at_ms: int_of(&row[4], "created_at")?,
    })
}
