//! The knowledge actor's operations (spec-mãe §4.2) and its handle.

use std::path::Path;

use tacdb::{
    AnkdCatalogToolRevision, AnkdEvidenceLookup, AnkdQualificationReceiptLookup,
    AnkdQualificationWorker, AnkdToolSearchResult, DataParams, DataValue,
    MAX_ANKD_EVIDENCE_KEY_BYTES, MAX_ANKD_SEARCH_QUESTION_BYTES, MAX_ANKD_TOOL_SEARCH_INVENTORY,
    Transaction,
};
use xt_domain::ids::{AgentId, OpId};
use xt_domain::knowledge::{
    ActivePointer, ActiveSet, Kind, KnowledgePin, KnowledgeRef, REQUIRED_ITEMS, RefRel, Reference,
    Revision, RevisionSummary, SealedRevision, canonical_json, item_uk, revision_sha256,
    revision_uk, validate_key,
};
use xt_domain::model::{
    Adapter, ModelMeta, RouteMeta, TACINFERENCE_CHAT_KEY, TACINFERENCE_D1_KEY, TaskClass,
};
use xt_domain::ports::{BoxFut, KnowledgeSource, OutboxEntry, StoreError};

use crate::actor::{
    ActorHandle, Blocked, BlockedKey, Cx, Lane, Row, abort, backup, begin_read, begin_read_durable,
    begin_write, blocked_keys, end_read, expect_one, finish, int_param, now_ms, opt_text_of,
    params, rollback, rows, rows_with_snapshot, text, text_of, uint_of,
};
use crate::error::{ErrorKind, StorageError, from_ankd_sdk};
use crate::outbox::KnowledgeMutation;
use crate::queries;

/// Rows per page of active items and summaries (each page reads one more row).
const PAGE: i64 = 256;
/// `kind` of the `:StorageOperation` written by an image import.
pub const IMPORT_OPERATION_KIND: &str = "import_image";
/// Key of the `:TacSetting` with the tacInference URL (spec S2a §6.6, step 3).
pub const TACINFERENCE_URL_SETTING: &str = "tacinference.url";
/// `StorageError.code` (kind `Data`) when two `:TacSetting` nodes share a key.
pub const TAC_SETTING_DUPLICATE: &str = "tac_setting_duplicate";
/// `StorageError.code` (kind `Validation`) of a route activation refused by its target.
pub const ROUTE_INVALID: &str = "route_invalid";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KnowledgeItem {
    pub active: Option<Revision>,
    /// Newest first.
    pub revisions: Vec<RevisionSummary>,
}

#[derive(Debug, Clone)]
pub struct ImportBatch {
    pub op_id: OpId,
    pub digest: String,
    pub items: Vec<SealedRevision>,
}

/// A `model/<key>` revision the import created inactive, because it would change the
/// destination of the active one (spec S2a §4.6).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingActivation {
    pub key: String,
    pub revision: u64,
}

/// `commit_id` is 0 when nothing was committed (`already_applied`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportReport {
    pub op_id: OpId,
    pub created: u32,
    pub unchanged: u32,
    pub already_applied: bool,
    pub commit_id: u64,
    /// Sorted by key. Empty when `already_applied`: that call wrote nothing.
    #[serde(default)]
    pub pending_activation: Vec<PendingActivation>,
}

/// A reference of an active revision to an item without an active revision.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingReference {
    pub source: KnowledgeRef,
    pub rel: RefRel,
    pub target: KnowledgeRef,
}

/// Sorted by source, `rel` and target; `truncated` when there were more than the limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingReferences {
    pub items: Vec<PendingReference>,
    pub truncated: bool,
}

/// Handle of the knowledge actor (cheap clone).
#[derive(Clone)]
pub struct KnowledgeHandle {
    actor: ActorHandle,
    agent: AgentId,
}

/// The blocking key of a definitional item.
pub(crate) fn item_key(kind: Kind, key: &str) -> String {
    format!("item:{}/{key}", kind.as_str())
}

/// The blocking keys of `REQUIRED_ITEMS`: `item:persona/build`, `item:training/system_prompt`.
pub(crate) fn required_block_keys() -> [String; 2] {
    REQUIRED_ITEMS.map(|(kind, key)| item_key(kind, key))
}

/// The blocking key of a bridge or import operation.
pub(crate) fn op_key(op_id: OpId) -> String {
    format!("op:{op_id}")
}

fn owned_ankd_question(question: &str) -> Result<String, StorageError> {
    if question.len() > MAX_ANKD_SEARCH_QUESTION_BYTES {
        return Err(StorageError::with_code(
            ErrorKind::Validation,
            "INVALID_ARGUMENT",
            "ANKD search question exceeds the byte limit",
        ));
    }
    Ok(question.to_owned())
}

impl KnowledgeHandle {
    pub(crate) fn new(actor: ActorHandle, agent: AgentId) -> Self {
        Self { actor, agent }
    }

    pub(crate) fn actor(&self) -> &ActorHandle {
        &self.actor
    }

    pub(crate) fn agent(&self) -> &AgentId {
        &self.agent
    }

    /// Read an exact ANKD qualification receipt with the snapshot observed by
    /// the bridge. The ordinary knowledge actor remains usable on bridges
    /// without ANKD support.
    pub async fn ankd_qualification_receipt(
        &self,
        tenant_id: u64,
        key: &str,
    ) -> Result<AnkdQualificationReceiptLookup, StorageError> {
        let key = key.to_owned();
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    conn.ankd_qualification_receipt(tenant_id, &key)
                        .await
                        .map_err(|error| from_ankd_sdk("read ANKD qualification receipt", error))
                })
            })
            .await
    }

    /// Search for a uniquely matched ANKD receipt at a durable snapshot
    /// within the given tenant.
    pub async fn ankd_search(
        &self,
        tenant_id: u64,
        question: &str,
    ) -> Result<AnkdQualificationReceiptLookup, StorageError> {
        let question = owned_ankd_question(question)?;
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    conn.ankd_search(tenant_id, &question)
                        .await
                        .map_err(|error| from_ankd_sdk("search ANKD qualification receipts", error))
                })
            })
            .await
    }

    /// Discover qualified tool revisions at one durable knowledge snapshot.
    /// The caller supplies the authorized inventory for the conversation.
    pub async fn ankd_tool_search(
        &self,
        tenant_id: u64,
        question: &str,
        inventory: &[AnkdCatalogToolRevision],
        limit: Option<usize>,
    ) -> Result<AnkdToolSearchResult, StorageError> {
        let question = owned_ankd_question(question)?;
        if inventory.len() > MAX_ANKD_TOOL_SEARCH_INVENTORY {
            return Err(StorageError::with_code(
                ErrorKind::Validation,
                "INVALID_ARGUMENT",
                "ANKD tool inventory exceeds the entry limit",
            ));
        }
        let inventory = inventory.to_vec();
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    conn.ankd_tool_search(tenant_id, &question, &inventory, limit)
                        .await
                        .map_err(|error| from_ankd_sdk("discover ANKD tools", error))
                })
            })
            .await
    }

    /// Retrieve verified matching excerpts in the tenant, optionally from
    /// the specified exact qualification key.
    pub async fn ankd_evidence(
        &self,
        tenant_id: u64,
        question: &str,
        key: Option<&str>,
    ) -> Result<AnkdEvidenceLookup, StorageError> {
        let question = owned_ankd_question(question)?;
        if key.is_some_and(|key| key.len() > MAX_ANKD_EVIDENCE_KEY_BYTES) {
            return Err(StorageError::with_code(
                ErrorKind::Validation,
                "INVALID_ARGUMENT",
                "ANKD evidence key exceeds the byte limit",
            ));
        }
        let key = key.map(str::to_owned);
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    conn.ankd_evidence(tenant_id, &question, key.as_deref())
                        .await
                        .map_err(|error| from_ankd_sdk("read ANKD evidence", error))
                })
            })
            .await
    }

    /// Qualify and publish into this actor's existing database with a local
    /// System One worker. The bridge verifies and persists the receipt.
    pub async fn ankd_qualify(
        &self,
        request: serde_json::Value,
        worker: AnkdQualificationWorker,
    ) -> Result<AnkdQualificationReceiptLookup, StorageError> {
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    conn.ankd_qualify(&request, &worker)
                        .await
                        .map_err(|error| from_ankd_sdk("qualify ANKD source", error))
                })
            })
            .await
    }

    /// The pins of every active item, read only from `:KnowledgeItem` nodes in one durable
    /// read (desenho 03b §4). A blocked or duplicated item is left out of the pins (see
    /// `pointers`) and listed in `blocked`.
    pub async fn active_set(&self) -> Result<ActiveSet, StorageError> {
        let agent = self.agent.clone();
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move { read_active_set(cx, &agent).await })
            })
            .await
    }

    /// Reads only `:KnowledgeItem` nodes. A blocked or duplicated item is left
    /// out (see `pointers`).
    pub async fn list_active(
        &self,
        kind: Option<Kind>,
    ) -> Result<Vec<ActivePointer>, StorageError> {
        let agent = self.agent.clone();
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move {
                    let (conn, blocked) = cx.parts()?;
                    let mut tx = begin_read(conn).await?;
                    let found = pointers(&mut tx, blocked, &agent).await;
                    end_read(tx).await;
                    Ok(found?
                        .into_iter()
                        .filter(|pointer| kind.is_none_or(|kind| pointer.kind == kind))
                        .collect())
                })
            })
            .await
    }

    /// NotFound if the key has no revision (an item created only by a reference has none).
    pub async fn item(&self, kind: Kind, key: &str) -> Result<KnowledgeItem, StorageError> {
        let agent = self.agent.clone();
        let key = key.to_owned();
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move { read_item(cx, &agent, kind, &key).await })
            })
            .await
    }

    /// Idempotent: same sha256 as the newest revision returns it unchanged.
    /// Creates the REFERS_TO edges of its meta.
    pub async fn create_revision(
        &self,
        revision: SealedRevision,
    ) -> Result<Revision, StorageError> {
        let agent = self.agent.clone();
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move { create_revision(cx, &agent, revision, None).await })
            })
            .await
    }

    /// Moves the ACTIVE edge. RevisionConflict when expected != active_revision; NotFound when
    /// revision does not exist. For `Kind::Route` the target is checked in the same
    /// transaction (spec S2a §4.3): a failure is `Validation` with code `route_invalid` and
    /// leaves the active revision as it was.
    pub async fn activate(
        &self,
        kind: Kind,
        key: &str,
        revision: u64,
        expected: Option<u64>,
    ) -> Result<ActivePointer, StorageError> {
        let agent = self.agent.clone();
        let key = key.to_owned();
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move { activate(cx, &agent, kind, &key, revision, expected).await })
            })
            .await
    }

    /// One transaction: StorageOperation(op_id, digest) + create (idempotent) + activate every
    /// item, except a `model/<key>` whose active revision has another destination: that one is
    /// created inactive and listed in `pending_activation`. A `model/<key>` with the same
    /// destination is sealed again with the credential of the active revision (spec S2a §4.6).
    /// `route` items are refused (`Validation`): they never come from an image.
    pub async fn import(&self, batch: ImportBatch) -> Result<ImportReport, StorageError> {
        let agent = self.agent.clone();
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move { import(cx, &agent, batch).await })
            })
            .await
    }

    /// The value of `:TacSetting {key}`, read with `LIMIT 2`. Two nodes on the key are `Data`
    /// with code `tac_setting_duplicate`.
    pub async fn tac_setting(&self, key: &str) -> Result<Option<String>, StorageError> {
        validate_key(key).map_err(validation)?;
        let key = key.to_owned();
        self.actor
            .call(Lane::Low, move |cx| {
                Box::pin(async move {
                    let (conn, _) = cx.parts()?;
                    let mut tx = begin_read(conn).await?;
                    let found = read_tac_setting(&mut tx, &key).await;
                    end_read(tx).await;
                    found
                })
            })
            .await
    }

    /// Upsert of `:TacSetting {key, value, updated_at}` by key (index `tac_setting_key`), with
    /// the duplicate rule of `tac_setting`. The caller validates the value.
    pub async fn set_tac_setting(&self, key: &str, value: &str) -> Result<(), StorageError> {
        validate_key(key).map_err(validation)?;
        let key = key.to_owned();
        let value = value.to_owned();
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move { write_tac_setting(cx, &key, &value).await })
            })
            .await
    }

    /// References of active revisions to items without an active revision, sorted;
    /// truncated past `limit`.
    pub async fn pending_references(&self, limit: u32) -> Result<PendingReferences, StorageError> {
        let agent = self.agent.clone();
        self.actor
            .call(Lane::Low, move |cx| {
                Box::pin(async move { read_pending_references(cx, &agent, limit).await })
            })
            .await
    }

    /// Online backup of a durable snapshot (`out` absolute, new).
    pub async fn backup(&self, out: &Path) -> Result<tacdb::BackupSummary, StorageError> {
        backup(&self.actor, out).await
    }

    /// Bridge transaction 2 (SPEC §10.2.3). Returns the knowledge commit_id. KeyConflict on digest mismatch.
    pub async fn apply_outbox(&self, entry: OutboxEntry) -> Result<u64, StorageError> {
        Ok(self.apply_outbox_detailed(entry).await?.0)
    }

    /// Like `apply_outbox`, and tells whether the operation was already applied (commit id 0).
    pub(crate) async fn apply_outbox_detailed(
        &self,
        entry: OutboxEntry,
    ) -> Result<(u64, bool), StorageError> {
        let agent = self.agent.clone();
        self.actor
            .call(Lane::Normal, move |cx| {
                Box::pin(async move { apply_outbox(cx, &agent, entry).await })
            })
            .await
    }

    /// Reads the REQUIRED_ITEMS at open (decision 19). Conflicts become blocks; only bridge errors fail.
    pub(crate) async fn check_required(&self) -> Result<(), StorageError> {
        let agent = self.agent.clone();
        self.actor
            .call(Lane::High, move |cx| {
                Box::pin(async move { check_required(cx, &agent).await })
            })
            .await
    }

    /// Keys refused after a `storage_key_conflict` (spec-mãe §11.4).
    pub async fn blocked_keys(&self) -> Result<Vec<BlockedKey>, StorageError> {
        blocked_keys(&self.actor).await
    }

    /// Blocks `key` and emits the `storage_key_conflict` diagnostic (decision 1).
    /// Does nothing when the key is already blocked.
    pub(crate) async fn block(&self, key: String, reason: String) -> Result<(), StorageError> {
        self.actor
            .call(Lane::Control, move |cx| {
                Box::pin(async move {
                    let blocked = cx.blocked_mut();
                    if blocked.check(&key).is_ok() {
                        blocked.block(&key, reason);
                    }
                    Ok(())
                })
            })
            .await
    }

    pub(crate) async fn is_blocked(&self, key: String) -> Result<bool, StorageError> {
        self.actor
            .call(Lane::Control, move |cx| {
                Box::pin(async move { Ok(cx.blocked().check(&key).is_err()) })
            })
            .await
    }
}

impl KnowledgeSource for KnowledgeHandle {
    fn active_set(&self) -> BoxFut<'_, Result<ActiveSet, StoreError>> {
        Box::pin(async move { Ok(KnowledgeHandle::active_set(self).await?) })
    }

    fn pinned(&self, pins: &[KnowledgePin]) -> BoxFut<'_, Result<Vec<Revision>, StoreError>> {
        let pins = pins.to_vec();
        let agent = self.agent.clone();
        Box::pin(async move {
            Ok(self
                .actor
                .call(Lane::High, move |cx| {
                    Box::pin(async move { read_pinned(cx, &agent, &pins).await })
                })
                .await?)
        })
    }
}

// ---------------------------------------------------------------------------
// Reads

fn decode_revision(row: &Row) -> Result<Revision, StorageError> {
    let agent = AgentId::parse(&text_of(&row[0], "agent")?)
        .map_err(|error| StorageError::new(ErrorKind::Data, error.to_string()))?;
    Ok(Revision {
        agent,
        kind: kind_of(&row[1], "kind")?,
        key: text_of(&row[2], "key")?,
        revision: uint_of(&row[3], "revision")?,
        content: text_of(&row[4], "content")?,
        meta_jcs: text_of(&row[5], "meta")?,
        bytes: uint_of(&row[6], "bytes")?,
        sha256: text_of(&row[7], "sha256")?,
        origin: text_of(&row[8], "origin")?,
        created_at_ms: crate::actor::int_of(&row[9], "created_at")?,
    })
}

fn verify_revision_seal(revision: &Revision, uk: &str) -> Result<(), StorageError> {
    if revision_uk(
        &revision.agent,
        revision.kind,
        &revision.key,
        revision.revision,
    ) != uk
    {
        return Err(StorageError::new(
            ErrorKind::Data,
            format!("{uk:?}: stored revision identity mismatch"),
        ));
    }
    let origin = revision
        .origin
        .parse()
        .map_err(|error: xt_domain::DomainError| {
            StorageError::new(ErrorKind::Data, error.to_string())
        })?;
    SealedRevision {
        kind: revision.kind,
        key: revision.key.clone(),
        content: revision.content.clone(),
        meta_jcs: revision.meta_jcs.clone(),
        bytes: revision.bytes,
        sha256: revision.sha256.clone(),
        origin,
    }
    .verify()
    .map_err(|error| StorageError::new(ErrorKind::Data, format!("{uk:?}: {error}")))
}

/// The revision with `uk`; a second node with the same `uk` blocks `block_key`.
async fn revision_by_uk(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    uk: &str,
    block_key: &str,
) -> Result<Option<Revision>, StorageError> {
    let found = rows(tx, &queries::REVISION_BY_UK, &params([("uk", text(uk))])).await?;
    match found.as_slice() {
        [] => Ok(None),
        [row] => decode_revision(row).map(Some),
        _ => Err(blocked.block(block_key, format!("two revision nodes share uk {uk:?}"))),
    }
}

pub(crate) fn kind_of(value: &DataValue, field: &str) -> Result<Kind, StorageError> {
    Kind::parse(&text_of(value, field)?)
        .map_err(|error| StorageError::new(ErrorKind::Data, error.to_string()))
}

pub(crate) fn rel_of(value: &DataValue, field: &str) -> Result<RefRel, StorageError> {
    let rel = text_of(value, field)?;
    [
        RefRel::UsesTool,
        RefRel::RunsAs,
        RefRel::ExpandsSkill,
        RefRel::ForProfile,
        RefRel::RoutesTo,
    ]
    .into_iter()
    .find(|known| known.as_str() == rel)
    .ok_or_else(|| StorageError::new(ErrorKind::Data, format!("{field} {rel:?} is unknown")))
}

fn opt_uint_of(value: &DataValue, field: &str) -> Result<Option<u64>, StorageError> {
    match value {
        DataValue::Null => Ok(None),
        other => uint_of(other, field).map(Some),
    }
}

/// One `:KnowledgeItem` (desenho 03b §3): `latest` is 0 before the first revision.
pub(crate) struct ItemRow {
    pub(crate) kind: Kind,
    pub(crate) key: String,
    pub(crate) latest: u64,
    /// `active_revision` and `active_sha256`.
    pub(crate) active: Option<(u64, String)>,
}

impl ItemRow {
    fn active_revision(&self) -> Option<u64> {
        self.active.as_ref().map(|(revision, _)| *revision)
    }
}

fn decode_item(row: &Row) -> Result<ItemRow, StorageError> {
    let active = match (
        opt_uint_of(&row[3], "active_revision")?,
        opt_text_of(&row[4], "active_sha256")?,
    ) {
        (Some(revision), Some(sha256)) => Some((revision, sha256)),
        (None, None) => None,
        _ => {
            return Err(StorageError::new(
                ErrorKind::Data,
                "active_revision and active_sha256 disagree",
            ));
        }
    };
    Ok(ItemRow {
        kind: kind_of(&row[0], "kind")?,
        key: text_of(&row[1], "key")?,
        latest: uint_of(&row[2], "latest_revision")?,
        active,
    })
}

/// The item of `kind/key`; a second node with the same `uk` blocks it.
pub(crate) async fn item_row(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    kind: Kind,
    key: &str,
) -> Result<Option<ItemRow>, StorageError> {
    let uk = item_uk(agent, kind, key);
    let found = rows(tx, &queries::ITEM_BY_UK, &params([("uk", text(uk))])).await?;
    match found.as_slice() {
        [] => Ok(None),
        [row] => decode_item(row).map(Some),
        _ => Err(blocked.block(&item_key(kind, key), "two items share uk")),
    }
}

/// The item of `kind/key` with at least one revision; NotFound otherwise.
async fn item_with_revisions(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    kind: Kind,
    key: &str,
) -> Result<ItemRow, StorageError> {
    item_row(tx, blocked, agent, kind, key)
        .await?
        .filter(|item| item.latest > 0)
        .ok_or_else(|| {
            StorageError::new(
                ErrorKind::NotFound,
                format!("no revision of {}/{key}", kind.as_str()),
            )
        })
}

/// Every active item of the agent, ordered by `uk`. An item in conflict is
/// left out: already blocked, or with two nodes on its `uk`, which blocks
/// it now and emits the diagnostic (decision 1). The others are returned.
///
/// Pages are read with one row of lookahead (`LIMIT PAGE + 1`, cursor
/// `uk > $after`): the extra row is taken only when it repeats the last `uk`
/// of the page, so two copies split by the page boundary are still adjacent;
/// otherwise it is left for the next page. The cursor is the last `uk` taken,
/// which is greater than the previous one, so the loop always advances.
async fn pointers(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
) -> Result<Vec<ActivePointer>, StorageError> {
    Ok(pointer_pages(tx, blocked, agent).await?.0)
}

/// `pointers`, plus the `(snapshot, durable)` of the DataStats of each page read.
async fn pointer_pages(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
) -> Result<(Vec<ActivePointer>, Vec<(u64, bool)>), StorageError> {
    let mut out: Vec<(String, ActivePointer)> = Vec::new();
    let mut pages = Vec::new();
    let mut last_uk: Option<String> = None;
    let mut after = String::new();
    loop {
        let (page, snapshot, durable) = rows_with_snapshot(
            tx,
            &queries::ITEM_ACTIVE_PAGE,
            &params([
                ("agent", text(agent.as_str())),
                ("after", text(after.as_str())),
                ("limit", DataValue::Int(PAGE + 1)),
            ]),
        )
        .await?;
        pages.push((snapshot, durable));
        let full = page.len() as i64 > PAGE;
        for (index, row) in page.into_iter().enumerate() {
            let uk = text_of(&row[0], "uk")?;
            if index as i64 == PAGE && last_uk.as_deref() != Some(uk.as_str()) {
                break;
            }
            let kind = kind_of(&row[1], "kind")?;
            let key = text_of(&row[2], "key")?;
            let block_key = item_key(kind, &key);
            if last_uk.as_deref() == Some(uk.as_str()) {
                if out.last().is_some_and(|(last, _)| *last == uk) {
                    out.pop();
                }
                if blocked.check(&block_key).is_ok() {
                    blocked.block(&block_key, "two items share uk");
                }
                continue;
            }
            last_uk = Some(uk.clone());
            if blocked.check(&block_key).is_err() {
                continue;
            }
            let pointer = ActivePointer {
                kind,
                key,
                revision: uint_of(&row[3], "revision")?,
                sha256: text_of(&row[4], "sha256")?,
            };
            out.push((uk, pointer));
        }
        match &last_uk {
            Some(last) if full => after = last.clone(),
            _ => break,
        }
    }
    let pointers = out.into_iter().map(|(_, pointer)| pointer).collect();
    Ok((pointers, pages))
}

/// The snapshot shared by every page of a durable read; `Data` when a page is not
/// durable or was read at another snapshot.
fn durable_snapshot(pages: &[(u64, bool)]) -> Result<u64, StorageError> {
    let Some(&(snapshot, _)) = pages.first() else {
        return Err(StorageError::new(
            ErrorKind::Data,
            "active set: no page read",
        ));
    };
    for (index, &(page_snapshot, durable)) in pages.iter().enumerate() {
        if !durable {
            return Err(StorageError::new(
                ErrorKind::Data,
                format!("active set: page {index} is not durable"),
            ));
        }
        if page_snapshot != snapshot {
            return Err(StorageError::new(
                ErrorKind::Data,
                format!("active set: page {index} at snapshot {page_snapshot}, not {snapshot}"),
            ));
        }
    }
    Ok(snapshot)
}

/// The items blocked in the actor (`item:<kind>/<key>`, split at the first `/`), sorted
/// like the pins; other keys, and kinds that do not parse, are not items.
fn blocked_items(blocked: &Blocked) -> Vec<KnowledgeRef> {
    let mut items: Vec<KnowledgeRef> = blocked
        .list()
        .into_iter()
        .filter_map(|entry| {
            let (kind, key) = entry.key.strip_prefix("item:")?.split_once('/')?;
            Some(KnowledgeRef {
                kind: Kind::parse(kind).ok()?,
                key: key.to_owned(),
            })
        })
        .collect();
    items.sort_by(|a, b| (a.kind.as_str(), &a.key).cmp(&(b.kind.as_str(), &b.key)));
    items
}

async fn read_active_set(cx: &mut Cx, agent: &AgentId) -> Result<ActiveSet, StorageError> {
    let (conn, blocked) = cx.parts()?;
    let mut tx = begin_read_durable(conn).await?;
    let result = pointer_pages(&mut tx, blocked, agent).await;
    end_read(tx).await;
    let (pointers, pages) = result?;
    let snapshot = durable_snapshot(&pages)?;
    let mut pins: Vec<KnowledgePin> = pointers
        .into_iter()
        .map(|pointer| KnowledgePin {
            kind: pointer.kind,
            key: pointer.key,
            revision: pointer.revision,
            sha256: pointer.sha256,
        })
        .collect();
    // `uk` order is not (kind.as_str(), key) order.
    pins.sort_by(|a, b| (a.kind.as_str(), &a.key).cmp(&(b.kind.as_str(), &b.key)));
    Ok(ActiveSet {
        pins,
        snapshot,
        blocked: blocked_items(blocked),
    })
}

/// Decision 19: each `REQUIRED_ITEMS` entry, in one read. These block the item (and so
/// degrade the integrity):
/// - a duplicated item;
/// - an item that does not decode (`Data`, e.g. `active_revision` without `active_sha256`):
///   "required item unreadable", because every later read of it would fail;
/// - an item without an active revision that still has an ACTIVE edge;
/// - with an active revision, an ACTIVE edge that is not exactly one edge to
///   `revision_uk(active_revision)` with `active_sha256`;
/// - an active revision that is duplicated, missing or with another `sha256`.
///
/// An absent item, or one without an active revision nor ACTIVE edge, is fine. `KeyConflict`
/// (the item is already blocked) is not an error of the open; a bridge error is.
async fn check_required(cx: &mut Cx, agent: &AgentId) -> Result<(), StorageError> {
    let (conn, blocked) = cx.parts()?;
    let mut tx = begin_read(conn).await?;
    let result = async {
        for (kind, key) in REQUIRED_ITEMS {
            match check_required_item(&mut tx, blocked, agent, kind, key).await {
                Ok(()) => {}
                Err(error) if error.kind == ErrorKind::KeyConflict => {}
                Err(error) if error.kind == ErrorKind::Data => {
                    tracing::warn!(
                        kind = kind.as_str(),
                        key,
                        %error,
                        "required knowledge item is unreadable"
                    );
                    blocked.block(&item_key(kind, key), "required item unreadable");
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
    .await;
    end_read(tx).await;
    result
}

async fn check_required_item(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    kind: Kind,
    key: &str,
) -> Result<(), StorageError> {
    let block_key = item_key(kind, key);
    blocked.check(&block_key)?;
    let Some(item) = item_row(tx, blocked, agent, kind, key).await? else {
        return Ok(());
    };
    let targets = rows(
        tx,
        &queries::ITEM_ACTIVE_TARGET,
        &params([("uk", text(item_uk(agent, kind, key)))]),
    )
    .await?;
    let Some((number, sha256)) = item.active else {
        if targets.is_empty() {
            return Ok(());
        }
        return Err(blocked.block(&block_key, "ACTIVE edge without active_revision"));
    };
    let expected_uk = revision_uk(agent, kind, key, number);
    let edge_agrees = match targets.as_slice() {
        [row] => {
            text_of(&row[0], "revision_uk")? == expected_uk && text_of(&row[1], "sha256")? == sha256
        }
        _ => false,
    };
    if !edge_agrees {
        return Err(blocked.block(&block_key, "ACTIVE edge disagrees with active_revision"));
    }
    match revision_by_uk(tx, blocked, &expected_uk, &block_key).await? {
        Some(revision) if revision.sha256 == sha256 => Ok(()),
        _ => Err(blocked.block(&block_key, "active revision missing or altered")),
    }
}

async fn read_pinned(
    cx: &mut Cx,
    agent: &AgentId,
    pins: &[KnowledgePin],
) -> Result<Vec<Revision>, StorageError> {
    let (conn, blocked) = cx.parts()?;
    let mut tx = begin_read(conn).await?;
    let result = async {
        let mut out = Vec::with_capacity(pins.len());
        for pin in pins {
            let block_key = item_key(pin.kind, &pin.key);
            blocked.check(&block_key)?;
            let uk = revision_uk(agent, pin.kind, &pin.key, pin.revision);
            match revision_by_uk(&mut tx, blocked, &uk, &block_key).await? {
                Some(revision) if revision.sha256 == pin.sha256 => {
                    verify_revision_seal(&revision, &uk)?;
                    out.push(revision);
                }
                _ => {
                    return Err(StorageError::new(
                        ErrorKind::NotFound,
                        format!("pin {uk:?}"),
                    ));
                }
            }
        }
        Ok(out)
    }
    .await;
    end_read(tx).await;
    result
}

async fn read_item(
    cx: &mut Cx,
    agent: &AgentId,
    kind: Kind,
    key: &str,
) -> Result<KnowledgeItem, StorageError> {
    let block_key = item_key(kind, key);
    let (conn, blocked) = cx.parts()?;
    blocked.check(&block_key)?;
    let mut tx = begin_read(conn).await?;
    let result = async {
        let item = item_with_revisions(&mut tx, blocked, agent, kind, key).await?;
        let uk = item_uk(agent, kind, key);
        // Newest first, with one row of lookahead as in `pointers`: the extra
        // row is taken only when it repeats the last revision of the page.
        let mut revisions: Vec<RevisionSummary> = Vec::new();
        let mut before = i64::MAX;
        loop {
            let page = rows(
                &mut tx,
                &queries::REVISION_SUMMARIES,
                &params([
                    ("item_uk", text(uk.as_str())),
                    ("before", DataValue::Int(before)),
                    ("limit", DataValue::Int(PAGE + 1)),
                ]),
            )
            .await?;
            let full = page.len() as i64 > PAGE;
            for (index, row) in page.into_iter().enumerate() {
                let revision = uint_of(&row[0], "revision")?;
                if index as i64 == PAGE
                    && revisions.last().map(|last| last.revision) != Some(revision)
                {
                    break;
                }
                let summary = RevisionSummary {
                    revision,
                    sha256: text_of(&row[1], "sha256")?,
                    bytes: uint_of(&row[2], "bytes")?,
                    origin: text_of(&row[3], "origin")?,
                    created_at_ms: crate::actor::int_of(&row[4], "created_at")?,
                };
                if revisions
                    .last()
                    .is_some_and(|last| last.revision == summary.revision)
                {
                    return Err(blocked.block(
                        &block_key,
                        format!("two nodes for revision {}", summary.revision),
                    ));
                }
                revisions.push(summary);
            }
            match revisions.last() {
                Some(last) if full => before = last.revision as i64,
                _ => break,
            }
        }
        let newest = revisions.first().map(|summary| summary.revision);
        if newest != Some(item.latest) {
            return Err(StorageError::new(
                ErrorKind::Data,
                format!(
                    "latest_revision {} of {uk:?} disagrees with its newest revision {newest:?}",
                    item.latest
                ),
            ));
        }
        let active = match item.active {
            None => None,
            Some((number, sha256)) => {
                let uk = revision_uk(agent, kind, key, number);
                let revision = revision_by_uk(&mut tx, blocked, &uk, &block_key)
                    .await?
                    .filter(|revision| revision.sha256 == sha256)
                    .ok_or_else(|| {
                        StorageError::new(ErrorKind::Data, format!("active item to missing {uk:?}"))
                    })?;
                Some(revision)
            }
        };
        Ok(KnowledgeItem { active, revisions })
    }
    .await;
    end_read(tx).await;
    result
}

async fn read_pending_references(
    cx: &mut Cx,
    agent: &AgentId,
    limit: u32,
) -> Result<PendingReferences, StorageError> {
    let (conn, _) = cx.parts()?;
    let mut tx = begin_read(conn).await?;
    let found = rows(
        &mut tx,
        &queries::REFERENCES_PENDING,
        &params([
            ("agent", text(agent.as_str())),
            ("limit", DataValue::Int(i64::from(limit) + 1)),
        ]),
    )
    .await;
    end_read(tx).await;
    let found = found?;
    let limit = limit as usize;
    let items = found
        .iter()
        .take(limit)
        .map(|row| {
            Ok(PendingReference {
                source: KnowledgeRef {
                    kind: kind_of(&row[0], "kind")?,
                    key: text_of(&row[1], "key")?,
                },
                rel: rel_of(&row[2], "rel")?,
                target: KnowledgeRef {
                    kind: kind_of(&row[3], "target_kind")?,
                    key: text_of(&row[4], "target_key")?,
                },
            })
        })
        .collect::<Result<_, StorageError>>()?;
    Ok(PendingReferences {
        items,
        truncated: found.len() > limit,
    })
}

// ---------------------------------------------------------------------------
// Writes

/// Parameters of `revision_create` for revision `number`, with the item's new `latest`.
pub(crate) fn sealed_params(
    agent: &AgentId,
    sealed: &SealedRevision,
    number: u64,
    latest: u64,
    created_at_ms: i64,
) -> Result<DataParams, StorageError> {
    Ok(params([
        (
            "uk",
            text(revision_uk(agent, sealed.kind, &sealed.key, number)),
        ),
        ("item_uk", text(item_uk(agent, sealed.kind, &sealed.key))),
        ("agent", text(agent.as_str())),
        ("kind", text(sealed.kind.as_str())),
        ("key", text(sealed.key.as_str())),
        ("revision", int_param(number, "revision")?),
        ("content", text(sealed.content.as_str())),
        ("meta", text(sealed.meta_jcs.as_str())),
        ("bytes", int_param(sealed.bytes, "bytes")?),
        ("sha256", text(sealed.sha256.as_str())),
        ("origin", text(sealed.origin.to_string())),
        ("created_at", DataValue::Int(created_at_ms)),
        ("latest", int_param(latest, "latest")?),
    ]))
}

fn validation(error: xt_domain::DomainError) -> StorageError {
    StorageError::new(ErrorKind::Validation, error.to_string())
}

/// The item of `kind/key`, created empty (`latest_revision` 0, nothing active)
/// when it does not exist. A blocked or duplicated item is a `KeyConflict`.
async fn ensure_item(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    kind: Kind,
    key: &str,
) -> Result<ItemRow, StorageError> {
    blocked.check(&item_key(kind, key))?;
    if let Some(item) = item_row(tx, blocked, agent, kind, key).await? {
        return Ok(item);
    }
    let created = rows(
        tx,
        &queries::ITEM_CREATE,
        &params([
            ("uk", text(item_uk(agent, kind, key))),
            ("agent", text(agent.as_str())),
            ("kind", text(kind.as_str())),
            ("key", text(key)),
            ("latest", DataValue::Int(0)),
            ("now", DataValue::Int(now_ms())),
        ]),
    )
    .await?;
    expect_one(created.len(), &queries::ITEM_CREATE)?;
    Ok(ItemRow {
        kind,
        key: key.to_owned(),
        latest: 0,
        active: None,
    })
}

/// One `REFERS_TO {rel}` edge from the revision `revision_uk` to each target,
/// creating the targets that do not exist yet (decision 10).
async fn write_references(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    revision_uk: &str,
    refs: &[Reference],
) -> Result<(), StorageError> {
    for reference in refs {
        let target = &reference.target;
        ensure_item(tx, blocked, agent, target.kind, &target.key).await?;
        let created = rows(
            tx,
            &queries::REFERENCE_CREATE,
            &params([
                ("revision_uk", text(revision_uk)),
                ("target_uk", text(item_uk(agent, target.kind, &target.key))),
                ("rel", text(reference.rel.as_str())),
            ]),
        )
        .await?;
        expect_one(created.len(), &queries::REFERENCE_CREATE)?;
    }
    Ok(())
}

/// Writes revision `number` (or latest + 1) unless the newest one already has the same sha256.
/// Returns the revision and whether a node was created.
pub(crate) async fn write_revision(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    sealed: &SealedRevision,
    exact: Option<u64>,
) -> Result<(Revision, bool), StorageError> {
    let block_key = item_key(sealed.kind, &sealed.key);
    blocked.check(&block_key)?;
    let item = ensure_item(tx, blocked, agent, sealed.kind, &sealed.key).await?;
    let number = match exact {
        Some(number) => number,
        None if item.latest == 0 => 1,
        None => {
            let uk = revision_uk(agent, sealed.kind, &sealed.key, item.latest);
            let newest = revision_by_uk(tx, blocked, &uk, &block_key)
                .await?
                .ok_or_else(|| {
                    StorageError::new(ErrorKind::Data, format!("latest revision missing: {uk:?}"))
                })?;
            if newest.sha256 == sealed.sha256 {
                return Ok((newest, false));
            }
            item.latest + 1
        }
    };
    let uk = revision_uk(agent, sealed.kind, &sealed.key, number);
    // spec-mãe §11.4: read the unique key with LIMIT 2 before creating.
    if let Some(existing) = revision_by_uk(tx, blocked, &uk, &block_key).await? {
        if existing.sha256 == sealed.sha256 {
            return Ok((existing, false));
        }
        return Err(StorageError::with_code(
            ErrorKind::DuplicateKey,
            "duplicate_key",
            format!("{uk:?} already exists with other content"),
        ));
    }
    let created_at_ms = now_ms();
    let query = queries::revision_create(sealed.kind);
    let created = rows(
        tx,
        query,
        &sealed_params(
            agent,
            sealed,
            number,
            item.latest.max(number),
            created_at_ms,
        )?,
    )
    .await?;
    expect_one(created.len(), query)?;
    // `verify()` already validated the meta, so this does not fail in practice.
    let references = sealed.references().map_err(validation)?;
    write_references(tx, blocked, agent, &uk, &references).await?;
    Ok((
        Revision {
            agent: agent.clone(),
            kind: sealed.kind,
            key: sealed.key.clone(),
            revision: number,
            content: sealed.content.clone(),
            meta_jcs: sealed.meta_jcs.clone(),
            bytes: sealed.bytes,
            sha256: sealed.sha256.clone(),
            origin: sealed.origin.to_string(),
            created_at_ms,
        },
        true,
    ))
}

pub(crate) async fn create_revision(
    cx: &mut Cx,
    agent: &AgentId,
    sealed: SealedRevision,
    exact: Option<u64>,
) -> Result<Revision, StorageError> {
    sealed.verify().map_err(validation)?;
    let (conn, blocked) = cx.parts()?;
    let mut tx = begin_write(conn).await?;
    let result = write_revision(&mut tx, blocked, agent, &sealed, exact).await;
    match result {
        Ok((revision, true)) => Ok(finish(tx, Ok(revision), "create revision").await?.0),
        Ok((revision, false)) => {
            rollback(tx, "without changes").await;
            Ok(revision)
        }
        Err(error) => Err(abort(tx, error).await),
    }
}

/// Moves the ACTIVE edge of `item` to `revision` (decision 9); returns false
/// when it already pointed there. Two ACTIVE edges block the item; a count
/// that `active_revision` does not promise is `Data`.
async fn set_active(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    item: &ItemRow,
    revision: &Revision,
) -> Result<bool, StorageError> {
    if item.active_revision() == Some(revision.revision) {
        return Ok(false);
    }
    let uk = item_uk(agent, item.kind, &item.key);
    let removed = rows(
        tx,
        &queries::ITEM_ACTIVE_UNLINK,
        &params([("uk", text(uk.as_str()))]),
    )
    .await?;
    if removed.len() > 1 {
        return Err(blocked.block(&item_key(item.kind, &item.key), "two ACTIVE edges"));
    }
    if removed.len() != usize::from(item.active.is_some()) {
        return Err(StorageError::new(
            ErrorKind::Data,
            format!("{uk:?}: ACTIVE edge disagrees with active_revision"),
        ));
    }
    let linked = rows(
        tx,
        &queries::ITEM_ACTIVE_LINK,
        &params([
            ("uk", text(uk.as_str())),
            (
                "revision_uk",
                text(revision_uk(agent, item.kind, &item.key, revision.revision)),
            ),
            ("revision", int_param(revision.revision, "revision")?),
            ("sha256", text(revision.sha256.as_str())),
            ("now", DataValue::Int(now_ms())),
        ]),
    )
    .await?;
    expect_one(linked.len(), &queries::ITEM_ACTIVE_LINK)?;
    Ok(true)
}

async fn activate(
    cx: &mut Cx,
    agent: &AgentId,
    kind: Kind,
    key: &str,
    number: u64,
    expected: Option<u64>,
) -> Result<ActivePointer, StorageError> {
    let block_key = item_key(kind, key);
    let (conn, blocked) = cx.parts()?;
    blocked.check(&block_key)?;
    let mut tx = begin_write(conn).await?;
    let result = async {
        let item = item_with_revisions(&mut tx, blocked, agent, kind, key).await?;
        let uk = revision_uk(agent, kind, key, number);
        let revision = revision_by_uk(&mut tx, blocked, &uk, &block_key)
            .await?
            .ok_or_else(|| StorageError::new(ErrorKind::NotFound, format!("no revision {uk:?}")))?;
        // spec-mãe §4.2: the ACTIVE edge only moves after the full validation of the revision.
        verify_revision_seal(&revision, &uk)?;
        let current = item.active_revision();
        if let Some(expected) = expected
            && current != Some(expected)
        {
            return Err(StorageError::with_code(
                ErrorKind::RevisionConflict,
                "revision_conflict",
                format!("expected active revision {expected}, current {current:?}"),
            ));
        }
        if kind == Kind::Route {
            check_route_target(&mut tx, blocked, agent, &revision).await?;
        }
        let changed = set_active(&mut tx, blocked, agent, &item, &revision).await?;
        Ok((
            ActivePointer {
                kind,
                key: key.to_owned(),
                revision: number,
                sha256: revision.sha256,
            },
            changed,
        ))
    }
    .await;
    match result {
        Ok((pointer, true)) => Ok(finish(tx, Ok(pointer), "activate").await?.0),
        Ok((pointer, false)) => {
            rollback(tx, "without changes").await;
            Ok(pointer)
        }
        Err(error) => Err(abort(tx, error).await),
    }
}

/// The active revision of `kind/key`, by the item's `active_revision`; None when the item does
/// not exist or has none. A blocked or duplicated item is a `KeyConflict`; an active revision
/// that is missing or has another `sha256` is `Data`.
async fn active_revision(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    kind: Kind,
    key: &str,
) -> Result<Option<Revision>, StorageError> {
    let block_key = item_key(kind, key);
    blocked.check(&block_key)?;
    let Some(item) = item_row(tx, blocked, agent, kind, key).await? else {
        return Ok(None);
    };
    let Some((number, sha256)) = item.active else {
        return Ok(None);
    };
    let uk = revision_uk(agent, kind, key, number);
    match revision_by_uk(tx, blocked, &uk, &block_key).await? {
        Some(revision) if revision.sha256 == sha256 => Ok(Some(revision)),
        _ => Err(StorageError::new(
            ErrorKind::Data,
            format!("active item to missing {uk:?}"),
        )),
    }
}

fn route_invalid(message: String) -> StorageError {
    StorageError::with_code(ErrorKind::Validation, ROUTE_INVALID, message)
}

/// The adapter of a profile the daemon synthesizes (spec S2a §4.5); None for other keys.
fn reserved_adapter(key: &str) -> Option<Adapter> {
    match key {
        TACINFERENCE_CHAT_KEY => Some(Adapter::OpenaiChat),
        TACINFERENCE_D1_KEY => Some(Adapter::Decisions),
        _ => None,
    }
}

/// The `ModelMeta` of a stored or verified `model/<key>` revision.
fn model_meta(key: &str, meta_jcs: &str) -> Result<ModelMeta, StorageError> {
    let value: serde_json::Value = serde_json::from_str(meta_jcs).map_err(|error| {
        StorageError::new(
            ErrorKind::Data,
            format!("model/{key}: meta is not JSON: {error}"),
        )
    })?;
    ModelMeta::from_value(key, &value)
        .map_err(|error| StorageError::new(ErrorKind::Data, format!("model/{key}: {error}")))
}

/// Spec S2a §4.3: the target of a route is `null`, a reserved key or a `model` with an active
/// revision, and its adapter is the one of the class (`classification` → `decisions`, the
/// others → `openai-chat`; a reserved key counts with the adapter of its synthesized profile).
async fn check_route_target(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    route: &Revision,
) -> Result<(), StorageError> {
    let name = format!("route/{}", route.key);
    let class =
        TaskClass::parse(&route.key).map_err(|error| route_invalid(format!("{name}: {error}")))?;
    let meta: RouteMeta = serde_json::from_str(&route.meta_jcs)
        .map_err(|error| StorageError::new(ErrorKind::Data, format!("{name}: {error}")))?;
    let Some(target) = meta.model else {
        return Ok(());
    };
    let adapter = match reserved_adapter(&target) {
        Some(adapter) => adapter,
        None => {
            let Some(active) = active_revision(tx, blocked, agent, Kind::Model, &target).await?
            else {
                return Err(route_invalid(format!(
                    "{name} -> model/{target}: no active revision"
                )));
            };
            model_meta(&target, &active.meta_jcs)?
                .adapter
                .ok_or_else(|| {
                    StorageError::new(ErrorKind::Data, format!("model/{target} has no adapter"))
                })?
        }
    };
    let needed = class.adapter();
    if adapter != needed {
        return Err(route_invalid(format!(
            "{name} -> model/{target}: adapter {}, the class needs {}",
            adapter.as_str(),
            needed.as_str()
        )));
    }
    Ok(())
}

/// Reads `:StorageOperation {op_id}`: Some(true) applied with the same digest,
/// a blocking error when the digest differs or the node is duplicated.
pub(crate) async fn operation_state(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    op_id: OpId,
    digest: &str,
) -> Result<bool, StorageError> {
    let key = op_key(op_id);
    let found = rows(
        tx,
        &queries::OPERATION_BY_ID,
        &params([("op_id", text(op_id.to_string()))]),
    )
    .await?;
    match found.as_slice() {
        [] => Ok(false),
        [row] => {
            let stored = text_of(&row[0], "digest")?;
            if stored == digest {
                Ok(true)
            } else {
                Err(blocked.block(
                    &key,
                    format!("op_id applied with digest {stored}, got {digest}"),
                ))
            }
        }
        _ => Err(blocked.block(&key, "two :StorageOperation nodes share op_id")),
    }
}

pub(crate) async fn record_operation(
    tx: &mut Transaction<'_>,
    op_id: OpId,
    digest: &str,
    kind: &str,
) -> Result<(), StorageError> {
    let created = rows(
        tx,
        &queries::OPERATION_CREATE,
        &params([
            ("op_id", text(op_id.to_string())),
            ("digest", text(digest)),
            ("kind", text(kind)),
            ("now", DataValue::Int(now_ms())),
        ]),
    )
    .await?;
    expect_one(created.len(), &queries::OPERATION_CREATE)
}

async fn import(
    cx: &mut Cx,
    agent: &AgentId,
    batch: ImportBatch,
) -> Result<ImportReport, StorageError> {
    for item in &batch.items {
        // Spec S2a §4.6: a route never comes from an image (`Kind::in_image` is false), and
        // importing one would activate it without the target check of `activate`.
        if !item.kind.in_image() {
            return Err(StorageError::new(
                ErrorKind::Validation,
                format!("{}/{} is never imported", item.kind.as_str(), item.key),
            ));
        }
        // Spec S2a §4.6: an image never carries a credential. The import keeps the local one of
        // an active profile with the same destination; one that came with the item would point
        // a new or pending profile at a secret chosen by a third party. The value is not echoed.
        if item.kind == Kind::Model && carries_credential(item) {
            return Err(StorageError::new(
                ErrorKind::Validation,
                format!(
                    "model/{} carries a credential; credentials are never imported",
                    item.key
                ),
            ));
        }
        item.verify().map_err(validation)?;
    }
    let (conn, blocked) = cx.parts()?;
    blocked.check(&op_key(batch.op_id))?;
    let mut tx = begin_write(conn).await?;
    let result = async {
        if operation_state(&mut tx, blocked, batch.op_id, &batch.digest).await? {
            return Ok(None);
        }
        let (mut created, mut unchanged) = (0u32, 0u32);
        let mut pending = Vec::new();
        for item in &batch.items {
            let (sealed, activate) = match import_plan(&mut tx, blocked, agent, item).await? {
                ImportStep::Active => {
                    unchanged += 1;
                    continue;
                }
                ImportStep::Activate(sealed) => (sealed, true),
                ImportStep::Pending(sealed) => (sealed, false),
            };
            let (revision, new) = write_revision(&mut tx, blocked, agent, &sealed, None).await?;
            if new {
                created += 1;
            } else {
                unchanged += 1;
            }
            if !activate {
                pending.push(PendingActivation {
                    key: item.key.clone(),
                    revision: revision.revision,
                });
                continue;
            }
            // Read again: the item may have been born in this batch, by a revision or a reference.
            let row = item_row(&mut tx, blocked, agent, item.kind, &item.key)
                .await?
                .ok_or_else(|| {
                    StorageError::new(
                        ErrorKind::Data,
                        format!("item {}/{} vanished", item.kind.as_str(), item.key),
                    )
                })?;
            set_active(&mut tx, blocked, agent, &row, &revision).await?;
        }
        record_operation(&mut tx, batch.op_id, &batch.digest, IMPORT_OPERATION_KIND).await?;
        pending.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(Some((created, unchanged, pending)))
    }
    .await;
    match result {
        Ok(Some(counts)) => {
            let ((created, unchanged, pending_activation), commit_id) =
                finish(tx, Ok(counts), "import").await?;
            Ok(ImportReport {
                op_id: batch.op_id,
                created,
                unchanged,
                already_applied: false,
                commit_id,
                pending_activation,
            })
        }
        Ok(None) => {
            rollback(tx, "without changes").await;
            Ok(ImportReport {
                op_id: batch.op_id,
                created: 0,
                unchanged: 0,
                already_applied: true,
                commit_id: 0,
                pending_activation: Vec::new(),
            })
        }
        Err(error) => Err(abort(tx, error).await),
    }
}

/// What the import does with one item (spec S2a §4.6).
enum ImportStep {
    /// Create (idempotent against the newest revision) and activate.
    Activate(SealedRevision),
    /// Create (idempotent against the newest revision) and leave inactive: `pending_activation`.
    Pending(SealedRevision),
    /// The item is the active revision already: nothing to write (`unchanged`).
    Active,
}

/// Only a `model/<key>` with an active revision differs from S1:
/// - another destination (`ModelMeta::same_destination` false): written as it came, inactive;
/// - the same destination: sealed again with the credential of the active revision (an image
///   never carries one, and the import must not erase the user's), then activated; when that
///   means the same as the active revision (same content and `ModelMeta`, so a `null`
///   credential or an empty `capabilities`/`tuning` spelled out on either side changes
///   nothing), nothing is written, even if a newer inactive one exists.
async fn import_plan(
    tx: &mut Transaction<'_>,
    blocked: &mut Blocked,
    agent: &AgentId,
    item: &SealedRevision,
) -> Result<ImportStep, StorageError> {
    if item.kind != Kind::Model {
        return Ok(ImportStep::Activate(item.clone()));
    }
    let Some(active) = active_revision(tx, blocked, agent, Kind::Model, &item.key).await? else {
        return Ok(ImportStep::Activate(item.clone()));
    };
    let incoming = model_meta(&item.key, &item.meta_jcs)?;
    let current = model_meta(&active.key, &active.meta_jcs)?;
    if !incoming.same_destination(&current) {
        return Ok(ImportStep::Pending(item.clone()));
    }
    let kept = incoming.with_credential(current.credential.clone());
    if item.content == active.content && kept == current {
        return Ok(ImportStep::Active);
    }
    Ok(ImportStep::Activate(reseal(item, &kept)?))
}

/// Whether the meta of `item` has a `credential` that is not `null`. A meta that is not JSON
/// is left to `verify`.
fn carries_credential(item: &SealedRevision) -> bool {
    serde_json::from_str::<serde_json::Value>(&item.meta_jcs)
        .is_ok_and(|meta| meta.get("credential").is_some_and(|value| !value.is_null()))
}

/// `item` with `meta` instead of its own: same content and origin, new `meta_jcs` and `sha256`.
fn reseal(item: &SealedRevision, meta: &ModelMeta) -> Result<SealedRevision, StorageError> {
    let meta_jcs = canonical_json(&meta.to_value()).map_err(validation)?;
    let resealed = SealedRevision {
        kind: item.kind,
        key: item.key.clone(),
        content: item.content.clone(),
        sha256: revision_sha256(&item.content, &meta_jcs),
        meta_jcs,
        bytes: item.bytes,
        origin: item.origin.clone(),
    };
    resealed.verify().map_err(validation)?;
    Ok(resealed)
}

async fn apply_outbox(
    cx: &mut Cx,
    agent: &AgentId,
    entry: OutboxEntry,
) -> Result<(u64, bool), StorageError> {
    let _ = agent;
    let mutation = KnowledgeMutation::from_entry(&entry)?;
    let (conn, blocked) = cx.parts()?;
    blocked.check(&op_key(entry.op_id))?;
    let mut tx = begin_write(conn).await?;
    let result = async {
        if operation_state(&mut tx, blocked, entry.op_id, &entry.digest).await? {
            return Ok(true);
        }
        match &mutation {
            KnowledgeMutation::CreateLearning(draft) => {
                let key = format!("learning:{}", draft.learning_id);
                blocked.check(&key)?;
                let found = rows(
                    &mut tx,
                    &queries::LEARNING_BY_ID,
                    &params([("learning_id", text(draft.learning_id.as_str()))]),
                )
                .await?;
                match found.len() {
                    0 => {}
                    1 => {
                        let owner = opt_text_of(&found[0][0], "op_id")?;
                        return Err(blocked.block(
                            &key,
                            format!("learning exists from op {owner:?} without its operation"),
                        ));
                    }
                    _ => return Err(blocked.block(&key, "two :Learning nodes share learning_id")),
                }
                let created = rows(
                    &mut tx,
                    &queries::LEARNING_CREATE,
                    &params([
                        ("learning_id", text(draft.learning_id.as_str())),
                        ("summary", text(draft.summary.as_str())),
                        ("detail", text(draft.detail.as_str())),
                        ("source_session_id", text(draft.source_session_id.as_str())),
                        ("source_event_id", text(draft.source_event_id.as_str())),
                        ("op_id", text(entry.op_id.to_string())),
                        ("now", DataValue::Int(now_ms())),
                    ]),
                )
                .await?;
                expect_one(created.len(), &queries::LEARNING_CREATE)?;
            }
        }
        record_operation(&mut tx, entry.op_id, &entry.digest, mutation.kind()).await?;
        Ok(false)
    }
    .await;
    match result {
        Ok(true) => {
            rollback(tx, "without changes").await;
            Ok((0, true))
        }
        Ok(false) => Ok((finish(tx, Ok(()), "apply outbox").await?.1, false)),
        Err(error) => Err(abort(tx, error).await),
    }
}

// ---------------------------------------------------------------------------
// Host settings (spec S2a §6.6)

async fn read_tac_setting(
    tx: &mut Transaction<'_>,
    key: &str,
) -> Result<Option<String>, StorageError> {
    let found = rows(tx, &queries::TAC_SETTING_GET, &params([("key", text(key))])).await?;
    match found.as_slice() {
        [] => Ok(None),
        [row] => text_of(&row[0], "value").map(Some),
        _ => Err(StorageError::with_code(
            ErrorKind::Data,
            TAC_SETTING_DUPLICATE,
            format!("two :TacSetting nodes share key {key:?}"),
        )),
    }
}

/// Reads the key with `LIMIT 2` and upserts it in the same transaction; the same value
/// writes nothing.
async fn write_tac_setting(cx: &mut Cx, key: &str, value: &str) -> Result<(), StorageError> {
    let (conn, _) = cx.parts()?;
    let mut tx = begin_write(conn).await?;
    let result = async {
        if read_tac_setting(&mut tx, key).await?.as_deref() == Some(value) {
            return Ok(false);
        }
        let written = rows(
            &mut tx,
            &queries::TAC_SETTING_UPSERT,
            &params([
                ("key", text(key)),
                ("value", text(value)),
                ("now", DataValue::Int(now_ms())),
            ]),
        )
        .await?;
        expect_one(written.len(), &queries::TAC_SETTING_UPSERT)?;
        Ok(true)
    }
    .await;
    match result {
        Ok(true) => finish(tx, Ok(()), "set tac setting").await.map(|_| ()),
        Ok(false) => {
            rollback(tx, "without changes").await;
            Ok(())
        }
        Err(error) => Err(abort(tx, error).await),
    }
}

/// A learning found by full-text search.
#[derive(Debug, Clone, PartialEq)]
pub struct LearningHit {
    pub learning_id: String,
    pub entity_id: u64,
    pub score: f64,
}

#[cfg(feature = "harness")]
/// Runs one of the `LEARNING_SEARCH_*` catalog queries over `learning_text`.
pub(crate) async fn search_learnings(
    actor: &ActorHandle,
    query: &'static queries::Query,
    q: String,
    limit: i64,
) -> Result<Vec<LearningHit>, StorageError> {
    actor
        .call(Lane::High, move |cx| {
            Box::pin(async move {
                let (conn, _) = cx.parts()?;
                let mut tx = begin_read(conn).await?;
                let found = rows(
                    &mut tx,
                    query,
                    &params([
                        ("index", text(crate::indexes::LEARNING_TEXT)),
                        ("q", text(q)),
                        ("limit", DataValue::Int(limit)),
                    ]),
                )
                .await;
                end_read(tx).await;
                found?
                    .iter()
                    .map(|row| {
                        Ok(LearningHit {
                            learning_id: text_of(&row[0], "learning_id")?,
                            entity_id: uint_of(&row[1], "entity_id")?,
                            score: match row[2] {
                                DataValue::Float(score) => score,
                                _ => {
                                    return Err(StorageError::new(
                                        ErrorKind::Data,
                                        "score is not a float",
                                    ));
                                }
                            },
                        })
                    })
                    .collect()
            })
        })
        .await
}
