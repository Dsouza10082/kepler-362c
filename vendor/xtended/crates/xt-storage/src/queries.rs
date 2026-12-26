//! The closed Cypher catalog (SPEC §10.5.5). This is the only file of the
//! workspace that contains query text. Every query is a `pub const` of type
//! [`Query`], registered in [`CATALOG`], with every value passed as a `$param`
//! (no quotes in the text). `tests/static_queries.rs` enforces all of this.
//!
//! To add a query (plan 04 adds the image database ones here): write a
//! `pub const NAME: Query = Query { .. }` below, give key lookups an
//! [`Examined::Scan`] cap and append `&NAME` to [`CATALOG`].

/// How the query is sent: `Read` by `query`/`query_stream`, `Write` by `exec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// The `examined` ceiling of a query (SPEC §10.5.4), checked by `tests/scale.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Examined {
    /// Not a key lookup: no ceiling is declared.
    NotChecked,
    /// Without a property index the lookup scans one label: at most
    /// `count(label) + slack` entities, never the whole graph.
    Scan { label: &'static str, slack: u64 },
}

/// `examined` of an index seek, measured on the pinned bridge (plan 03b, Task 4, Step 2):
/// `REVISION_BY_UK` examined 1 for an existing `uk` and 0 for an absent one, with 1 to
/// 2·10⁴ nodes in the label. A plan is cached; the engine makes it again once a count it
/// read moved by more than a quarter and at least 1 s has passed since it was made, so a
/// plan cached on an almost empty label may still scan during that second.
pub const INDEXED_EXAMINED: u64 = 1;

impl Examined {
    /// The ceiling for a database where `label` has `label_count` nodes.
    pub fn ceiling(self, label_count: u64) -> Option<u64> {
        match self {
            Self::NotChecked => None,
            Self::Scan { slack, .. } => Some(label_count + slack),
        }
    }

    /// With a property index on the looked-up property: at most `slack + INDEXED_EXAMINED`,
    /// whatever the size of the label. None for NotChecked.
    pub fn indexed_ceiling(self) -> Option<u64> {
        match self {
            Self::NotChecked => None,
            Self::Scan { slack, .. } => Some(slack + INDEXED_EXAMINED),
        }
    }
}

/// One catalog entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query {
    pub name: &'static str,
    pub version: u32,
    pub access: Access,
    pub examined: Examined,
    pub text: &'static str,
}

const fn read(name: &'static str, text: &'static str) -> Query {
    Query {
        name,
        version: 1,
        access: Access::Read,
        examined: Examined::NotChecked,
        text,
    }
}

const fn write(name: &'static str, text: &'static str) -> Query {
    Query {
        name,
        version: 1,
        access: Access::Write,
        examined: Examined::NotChecked,
        text,
    }
}

/// A key lookup that scans `label` (spec-mãe §11.4, `MATCH … {uk: $uk} … LIMIT 2`).
const fn lookup(name: &'static str, label: &'static str, text: &'static str) -> Query {
    lookup_with_slack(name, label, 1, text)
}

/// A key lookup whose `slack` also covers what it reads after the seek (edges, other nodes).
const fn lookup_with_slack(
    name: &'static str,
    label: &'static str,
    slack: u64,
    text: &'static str,
) -> Query {
    Query {
        name,
        version: 1,
        access: Access::Read,
        examined: Examined::Scan { label, slack },
        text,
    }
}

// ---------------------------------------------------------------------------
// Both databases: schema, probes, idempotence

pub const SCHEMA_CREATE: Query = write(
    "schema_create",
    "CREATE (s:TacSchema {role: $role, agent_id: $agent_id, schema_version: $schema_version, \
     created_at: $created_at, tacdb_build: $tacdb_build, capabilities: $capabilities}) \
     RETURN s.role AS role",
);

pub const SCHEMA_READ: Query = lookup(
    "schema_read",
    "TacSchema",
    "MATCH (s:TacSchema) RETURN s.role AS role, s.agent_id AS agent_id, \
     s.schema_version AS schema_version, s.capabilities AS capabilities LIMIT 2",
);

pub const SCHEMA_SET_CAPABILITIES: Query = write(
    "schema_set_capabilities",
    "MATCH (s:TacSchema) SET s.capabilities = $capabilities RETURN s.role AS role",
);

/// SPEC §10.10: label test in `WHERE`, planned without running.
pub const PROBE_LABEL_PREDICATE: Query = read(
    "probe_label_predicate",
    "EXPLAIN MATCH (n) WHERE n:TacSchema RETURN n.role AS role",
);

pub const OPERATION_BY_ID: Query = lookup(
    "operation_by_id",
    "StorageOperation",
    "MATCH (op:StorageOperation {op_id: $op_id}) RETURN op.digest AS digest, op.kind AS kind LIMIT 2",
);

pub const OPERATION_CREATE: Query = write(
    "operation_create",
    "CREATE (op:StorageOperation {op_id: $op_id, digest: $digest, kind: $kind, applied_at: $now}) \
     RETURN op.op_id AS op_id",
);

/// Audit record of a key conflict (desenho 03b §5), in its own transaction.
pub const FAILURE_CREATE: Query = write(
    "failure_create",
    "CREATE (f:Failure {failure_id: $failure_id, kind: $kind, key: $key, reason: $reason, \
     created_at: $now}) RETURN f.failure_id AS failure_id",
);

// ---------------------------------------------------------------------------
// Knowledge: items, revisions and edges (spec-mãe §4.2, desenho 03b §3)

macro_rules! revision_create {
    ($label:literal) => {
        concat!(
            "MATCH (i:KnowledgeItem {uk: $item_uk}) CREATE (r:",
            $label,
            ":KnowledgeRevision {uk: $uk, item_uk: $item_uk, agent: $agent, kind: $kind, ",
            "key: $key, revision: $revision, content: $content, meta: $meta, bytes: $bytes, ",
            "sha256: $sha256, origin: $origin, created_at: $created_at})-[:REVISION_OF]->(i) ",
            "SET i.latest_revision = $latest, i.updated_at = $created_at RETURN r.uk AS uk"
        )
    };
}

pub const REVISION_CREATE_PERSONA: Query =
    write("revision_create_persona", revision_create!("AgentPersona"));
pub const REVISION_CREATE_HEARTBEAT: Query = write(
    "revision_create_heartbeat",
    revision_create!("AgentHeartbeat"),
);
pub const REVISION_CREATE_TOOL: Query =
    write("revision_create_tool", revision_create!("AgentTool"));
pub const REVISION_CREATE_SUBAGENT: Query = write(
    "revision_create_subagent",
    revision_create!("SubagentProfile"),
);
pub const REVISION_CREATE_SKILL: Query = write("revision_create_skill", revision_create!("Skill"));
pub const REVISION_CREATE_COMMAND: Query =
    write("revision_create_command", revision_create!("Command"));
pub const REVISION_CREATE_TRAINING: Query = write(
    "revision_create_training",
    revision_create!("AgentTraining"),
);
pub const REVISION_CREATE_MODEL: Query =
    write("revision_create_model", revision_create!("ModelProfile"));
pub const REVISION_CREATE_ROUTE: Query =
    write("revision_create_route", revision_create!("ModelRoute"));

pub const REVISION_BY_UK: Query = lookup(
    "revision_by_uk",
    "KnowledgeRevision",
    "MATCH (r:KnowledgeRevision {uk: $uk}) RETURN r.agent AS agent, r.kind AS kind, r.key AS key, \
     r.revision AS revision, r.content AS content, r.meta AS meta, r.bytes AS bytes, \
     r.sha256 AS sha256, r.origin AS origin, r.created_at AS created_at LIMIT 2",
);

/// Newest first, below `$before`, by the non-unique index on `item_uk`.
pub const REVISION_SUMMARIES: Query = read(
    "revision_summaries",
    "MATCH (r:KnowledgeRevision {item_uk: $item_uk}) WHERE r.revision < $before \
     RETURN r.revision AS revision, r.sha256 AS sha256, r.bytes AS bytes, r.origin AS origin, \
     r.created_at AS created_at ORDER BY revision DESC LIMIT $limit",
);

pub const ITEM_BY_UK: Query = lookup(
    "item_by_uk",
    "KnowledgeItem",
    "MATCH (i:KnowledgeItem {uk: $uk}) RETURN i.kind AS kind, i.key AS key, \
     i.latest_revision AS latest_revision, i.active_revision AS active_revision, \
     i.active_sha256 AS active_sha256 LIMIT 2",
);

/// The ACTIVE edge of one item (two rows: a second edge). Two `MATCH` clauses so that the
/// plan enters by the item: written as one pattern, the `unsupported` path scanned
/// `:KnowledgeRevision` and the ACTIVE edges instead (examined 10 with 5 items, plan 03b Task 9).
pub const ITEM_ACTIVE_TARGET: Query = lookup_with_slack(
    "item_active_target",
    "KnowledgeItem",
    2,
    "MATCH (i:KnowledgeItem {uk: $uk}) MATCH (i)-[:ACTIVE]->(r:KnowledgeRevision) \
     RETURN r.uk AS revision_uk, r.sha256 AS sha256 LIMIT 2",
);

/// A new item without revision (`$latest` is 0) nor active revision.
pub const ITEM_CREATE: Query = write(
    "item_create",
    "CREATE (i:KnowledgeItem {uk: $uk, agent: $agent, kind: $kind, key: $key, \
     latest_revision: $latest, updated_at: $now}) RETURN i.uk AS uk",
);

/// One row per ACTIVE edge removed.
pub const ITEM_ACTIVE_UNLINK: Query = write(
    "item_active_unlink",
    "MATCH (i:KnowledgeItem {uk: $uk})-[a:ACTIVE]->(r:KnowledgeRevision) DELETE a \
     RETURN r.revision AS revision",
);

pub const ITEM_ACTIVE_LINK: Query = write(
    "item_active_link",
    "MATCH (i:KnowledgeItem {uk: $uk}) MATCH (r:KnowledgeRevision {uk: $revision_uk}) \
     CREATE (i)-[:ACTIVE]->(r) SET i.active_revision = $revision, i.active_sha256 = $sha256, \
     i.updated_at = $now RETURN i.uk AS uk",
);

/// "Revisões ativas" without content: one page of active items by `uk`.
pub const ITEM_ACTIVE_PAGE: Query = read(
    "item_active_page",
    "MATCH (i:KnowledgeItem) WHERE i.agent = $agent AND i.uk > $after \
     AND i.active_revision IS NOT NULL RETURN i.uk AS uk, i.kind AS kind, i.key AS key, \
     i.active_revision AS revision, i.active_sha256 AS sha256 ORDER BY uk LIMIT $limit",
);

pub const REFERENCE_CREATE: Query = write(
    "reference_create",
    "MATCH (r:KnowledgeRevision {uk: $revision_uk}) MATCH (t:KnowledgeItem {uk: $target_uk}) \
     CREATE (r)-[:REFERS_TO {rel: $rel}]->(t) RETURN t.uk AS uk",
);

/// References of active revisions to items without an active revision.
pub const REFERENCES_PENDING: Query = read(
    "references_pending",
    "MATCH (i:KnowledgeItem)-[:ACTIVE]->(r:KnowledgeRevision)-[f:REFERS_TO]->(t:KnowledgeItem) \
     WHERE i.agent = $agent AND t.active_revision IS NULL \
     RETURN i.kind AS kind, i.key AS key, f.rel AS rel, t.kind AS target_kind, \
     t.key AS target_key ORDER BY kind, key, rel, target_kind, target_key LIMIT $limit",
);

// ---------------------------------------------------------------------------
// Knowledge: learnings written through the outbox bridge, and their FTS queries

pub const LEARNING_BY_ID: Query = lookup(
    "learning_by_id",
    "Learning",
    "MATCH (l:Learning {learning_id: $learning_id}) RETURN l.op_id AS op_id, id(l) AS entity_id \
     LIMIT 2",
);

pub const LEARNING_CREATE: Query = write(
    "learning_create",
    "CREATE (l:Learning {learning_id: $learning_id, summary: $summary, detail: $detail, \
     source_session_id: $source_session_id, source_event_id: $source_event_id, op_id: $op_id, \
     created_at: $now}) RETURN l.learning_id AS learning_id",
);

/// Exact search, every analyzed term required (SPEC §10.6.3 step 1).
pub const LEARNING_SEARCH_STRICT: Query = read(
    "learning_search_strict",
    "CALL tacdb.fts.search($index, $q, {limit: $limit}) YIELD entity_id, score \
     MATCH (l:Learning) WHERE id(l) = entity_id \
     RETURN l.learning_id AS learning_id, entity_id, score ORDER BY score DESC, learning_id \
     LIMIT $limit",
);

/// Exact search, any one term (SPEC §10.6.3 step 2).
pub const LEARNING_SEARCH_LOOSE: Query = read(
    "learning_search_loose",
    "CALL tacdb.fts.search($index, $q, {min_match: 1, limit: $limit}) YIELD entity_id, score \
     MATCH (l:Learning) WHERE id(l) = entity_id \
     RETURN l.learning_id AS learning_id, entity_id, score ORDER BY score DESC, learning_id \
     LIMIT $limit",
);

pub const LEARNING_SEARCH_PREFIX: Query = read(
    "learning_search_prefix",
    "CALL tacdb.fts.search($index, $q, {prefix: true, limit: $limit}) YIELD entity_id, score \
     MATCH (l:Learning) WHERE id(l) = entity_id \
     RETURN l.learning_id AS learning_id, entity_id, score ORDER BY score DESC, learning_id \
     LIMIT $limit",
);

pub const LEARNING_SEARCH_FUZZY: Query = read(
    "learning_search_fuzzy",
    "CALL tacdb.fts.search($index, $q, {fuzzy: true, limit: $limit}) YIELD entity_id, score \
     MATCH (l:Learning) WHERE id(l) = entity_id \
     RETURN l.learning_id AS learning_id, entity_id, score ORDER BY score DESC, learning_id \
     LIMIT $limit",
);

// ---------------------------------------------------------------------------
// Knowledge: host settings (spec S2a §3.3 and §6.6, index S2a §4.2)

/// One `:TacSetting` by key. `LIMIT 2`: a second row is a duplicate.
pub const TAC_SETTING_GET: Query = lookup(
    "tac_setting_get",
    "TacSetting",
    "MATCH (s:TacSetting {key: $key}) RETURN s.value AS value LIMIT 2",
);
/// Upsert by key. The caller read `TAC_SETTING_GET` in the same transaction and found
/// at most one node, so this matches or creates exactly one.
pub const TAC_SETTING_UPSERT: Query = write(
    "tac_setting_upsert",
    "MERGE (s:TacSetting {key: $key}) SET s.value = $value, s.updated_at = $now \
     RETURN s.key AS key",
);

// ---------------------------------------------------------------------------
// Sessions (index §4.10)

pub const SESSION_BY_ID: Query = lookup(
    "session_by_id",
    "Session",
    "MATCH (s:Session {session_id: $session_id}) RETURN s.session_id AS session_id, \
     s.agent_id AS agent_id, s.phase AS phase, s.last_seq AS last_seq, \
     s.created_at AS created_at LIMIT 2",
);

pub const SESSION_CREATE: Query = write(
    "session_create",
    "CREATE (s:Session {session_id: $session_id, agent_id: $agent_id, phase: $phase, \
     last_seq: $last_seq, inbox_seq: $inbox_seq, created_at: $created_at}) \
     RETURN s.session_id AS session_id",
);

/// Zero rows: `last_seq` moved (sequence conflict) or the session is gone.
pub const SESSION_ADVANCE: Query = write(
    "session_advance",
    "MATCH (s:Session {session_id: $session_id}) WHERE s.last_seq = $expected_seq \
     SET s.last_seq = $last_seq, s.phase = $phase RETURN s.last_seq AS last_seq",
);

pub const SESSION_NEXT_ORDINAL: Query = write(
    "session_next_ordinal",
    "MATCH (s:Session {session_id: $session_id}) SET s.inbox_seq = s.inbox_seq + $one \
     RETURN s.inbox_seq AS ordinal",
);

pub const SESSIONS_BUSY: Query = read(
    "sessions_busy",
    "MATCH (s:Session) WHERE s.phase <> $idle AND s.phase <> $cancelled \
     RETURN s.session_id AS session_id ORDER BY session_id",
);

pub const SESSIONS_PAGE: Query = read(
    "sessions_page",
    "MATCH (s:Session) WHERE s.session_id < $before AND s.agent_id = $agent_id \
     RETURN s.session_id AS session_id, s.phase AS phase, s.created_at AS created_at, \
     s.inbox_seq AS inbox_seq ORDER BY session_id DESC LIMIT $limit",
);

pub const SESSION_FIRST_MESSAGE: Query = read(
    "session_first_message",
    "MATCH (s:Session {session_id: $session_id})-[:HAS_EVENT]->(e:SessionEvent) \
     WHERE e.type = $event_type RETURN e.payload AS payload, e.seq AS seq ORDER BY seq LIMIT 1",
);

pub const EVENT_BY_UK: Query = lookup(
    "event_by_uk",
    "SessionEvent",
    "MATCH (e:SessionEvent {uk: $uk}) RETURN e.event_id AS event_id LIMIT 2",
);

pub const EVENT_APPEND: Query = write(
    "event_append",
    "MATCH (s:Session {session_id: $session_id}) \
     CREATE (s)-[:HAS_EVENT]->(e:SessionEvent {uk: $uk, session_id: $session_id, seq: $seq, \
     event_id: $event_id, type: $type, schema_version: $schema_version, payload: $payload, \
     occurred_at: $occurred_at}) RETURN e.seq AS seq",
);

pub const EVENTS_AFTER: Query = read(
    "events_after",
    "MATCH (s:Session {session_id: $session_id})-[:HAS_EVENT]->(e:SessionEvent) \
     WHERE e.seq > $after RETURN e.seq AS seq, e.event_id AS event_id, \
     e.occurred_at AS occurred_at, e.payload AS payload ORDER BY seq LIMIT $limit",
);

pub const INBOX_BY_UK: Query = lookup(
    "inbox_by_uk",
    "SessionInbox",
    "MATCH (i:SessionInbox {uk: $uk}) RETURN i.message_id AS message_id LIMIT 2",
);

pub const INBOX_TEXT_BY_UK: Query = read(
    "inbox_text_by_uk",
    "MATCH (i:SessionInbox {uk: $uk}) \
     WHERE i.session_id = $session_id AND i.idempotency_key = $idempotency_key \
     RETURN i.text AS text LIMIT 2",
);

pub const INBOX_CREATE: Query = write(
    "inbox_create",
    "CREATE (i:SessionInbox:InboxPending {uk: $uk, session_id: $session_id, \
     message_id: $message_id, idempotency_key: $idempotency_key, mode: $mode, text: $text, \
     received_at: $received_at, ordinal: $ordinal, state: $state}) \
     RETURN i.message_id AS message_id",
);

pub const INBOX_PENDING: Query = read(
    "inbox_pending",
    "MATCH (i:InboxPending) WHERE i.session_id = $session_id \
     RETURN i.message_id AS message_id, i.mode AS mode, i.text AS text, \
     i.received_at AS received_at, i.ordinal AS ordinal ORDER BY ordinal LIMIT $limit",
);

pub const INBOX_PENDING_SESSIONS: Query = read(
    "inbox_pending_sessions",
    "MATCH (i:InboxPending) RETURN DISTINCT i.session_id AS session_id ORDER BY session_id",
);

pub const INBOX_CONSUME: Query = write(
    "inbox_consume",
    "MATCH (i:InboxPending) WHERE i.session_id = $session_id AND i.message_id = $message_id \
     SET i.state = $state REMOVE i:InboxPending RETURN i.message_id AS message_id",
);

pub const INBOX_BY_MESSAGE: Query = read(
    "inbox_by_message",
    "MATCH (i:SessionInbox) WHERE i.session_id = $session_id AND i.message_id = $message_id \
     RETURN i.state AS state LIMIT 2",
);

pub const TURN_BY_ID: Query = lookup(
    "turn_by_id",
    "Turn",
    "MATCH (t:Turn {turn_id: $turn_id}) RETURN t.final_text AS final_text, \
     t.outcome AS outcome LIMIT 2",
);

pub const TURN_CREATE: Query = write(
    "turn_create",
    "CREATE (t:Turn {turn_id: $turn_id, session_id: $session_id, user_text: $user_text, \
     final_text: $final_text, pins: $pins, pins_digest: $pins_digest, \
     knowledge_snapshot: $knowledge_snapshot, \
     recall_pins: $recall_pins, recall_digest: $recall_digest, outcome: $outcome}) \
     RETURN t.turn_id AS turn_id",
);

pub const TURN_UPDATE: Query = write(
    "turn_update",
    "MATCH (t:Turn {turn_id: $turn_id}) SET t.user_text = $user_text, \
     t.final_text = $final_text, t.pins = $pins, t.pins_digest = $pins_digest, \
     t.knowledge_snapshot = $knowledge_snapshot, \
     t.recall_pins = $recall_pins, t.recall_digest = $recall_digest, \
     t.outcome = $outcome RETURN t.turn_id AS turn_id",
);

/// Exact search over `session_turn_text` (the S1 catalog has it; S3 uses it).
pub const TURN_SEARCH_STRICT: Query = read(
    "turn_search_strict",
    "CALL tacdb.fts.search($index, $q, {limit: $limit}) YIELD entity_id, score \
     MATCH (t:Turn) WHERE id(t) = entity_id \
     RETURN t.turn_id AS turn_id, score ORDER BY score DESC, turn_id LIMIT $limit",
);

pub const GRANT_BY_ID: Query = lookup(
    "grant_by_id",
    "ApprovalGrant",
    "MATCH (g:ApprovalGrant {grant_id: $grant_id}) RETURN g.payload AS payload LIMIT 2",
);

pub const GRANT_CREATE: Query = write(
    "grant_create",
    "CREATE (g:ApprovalGrant {grant_id: $grant_id, session_id: $session_id, plan_id: $plan_id, \
     plan_revision: $plan_revision, plan_hash: $plan_hash, payload: $payload}) \
     RETURN g.grant_id AS grant_id",
);

pub const OUTBOX_BY_ID: Query = lookup(
    "outbox_by_id",
    "KnowledgeOutbox",
    "MATCH (o:KnowledgeOutbox {op_id: $op_id}) RETURN o.digest AS digest, o.state AS state \
     LIMIT 2",
);

pub const OUTBOX_CREATE: Query = write(
    "outbox_create",
    "CREATE (o:KnowledgeOutbox:OutboxPending {op_id: $op_id, kind: $kind, payload: $payload, \
     digest: $digest, state: $state, created_at: $created_at}) RETURN o.op_id AS op_id",
);

pub const OUTBOX_PENDING: Query = read(
    "outbox_pending",
    "MATCH (o:OutboxPending) WHERE o.op_id > $after RETURN o.op_id AS op_id, o.kind AS kind, \
     o.payload AS payload, o.digest AS digest, o.created_at AS created_at \
     ORDER BY op_id LIMIT $limit",
);

pub const OUTBOX_MARK_APPLIED: Query = write(
    "outbox_mark_applied",
    "MATCH (o:OutboxPending {op_id: $op_id}) SET o.state = $state, \
     o.knowledge_commit_id = $knowledge_commit_id REMOVE o:OutboxPending \
     RETURN o.op_id AS op_id",
);

// ---------------------------------------------------------------------------
// Harness only (feature `harness`): planting, scale data and SPEC §10.5.3 semantics

pub const HARNESS_SET_SCHEMA_VERSION: Query = write(
    "harness_set_schema_version",
    "MATCH (s:TacSchema) SET s.schema_version = $schema_version RETURN s.role AS role",
);

pub const HARNESS_FILL: Query = write(
    "harness_fill",
    "UNWIND range(1, $count) AS i CREATE (f:HarnessFiller {i: i}) RETURN count(f) AS created",
);

pub const HARNESS_COUNT_LABEL: Query = read(
    "harness_count_label",
    "MATCH (n) WHERE $label IN labels(n) RETURN count(n) AS count",
);

pub const HARNESS_COUNT_LEARNING: Query = read(
    "harness_count_learning",
    "MATCH (l:Learning {learning_id: $learning_id}) RETURN count(l) AS count",
);

pub const HARNESS_LEARNING_TEXTS: Query = read(
    "harness_learning_texts",
    "MATCH (l:Learning {learning_id: $learning_id}) RETURN l.learning_id AS learning_id, \
     l.summary AS summary, l.detail AS detail, l.source_session_id AS source_session_id, \
     l.source_event_id AS source_event_id",
);

pub const HARNESS_SEMANTICS: Query = read(
    "harness_semantics",
    "RETURN null = null AS null_eq_null, NOT null AS not_null, toLower($text) AS lowered, \
     $int = $float AS int_eq_float",
);

pub const HARNESS_MERGE_NUMBER: Query = write(
    "harness_merge_number",
    "MERGE (n:HarnessNumber {value: $value}) RETURN n.value AS value",
);

pub const HARNESS_COUNT_NUMBERS: Query = read(
    "harness_count_numbers",
    "MATCH (n:HarnessNumber) RETURN count(n) AS count",
);

/// A write sent through `query` on purpose, to observe `QUERY_WRITE_REQUIRES_EXEC`.
pub const HARNESS_WRITE_PROBE: Query = write(
    "harness_write_probe",
    "CREATE (n:HarnessProbe {value: $value}) RETURN n.value AS value",
);

/// Knowledge items with an integer `uk`: they never match a string key.
pub const HARNESS_FILL_ITEMS: Query = write(
    "harness_fill_items",
    "UNWIND range(1, $count) AS i CREATE (n:KnowledgeItem {uk: i + $base}) \
     RETURN count(n) AS created",
);

/// Revisions with an integer `uk` and `item_uk`: they never match a string key.
pub const HARNESS_FILL_REVISIONS: Query = write(
    "harness_fill_revisions",
    "UNWIND range(1, $count) AS i \
     CREATE (r:KnowledgeRevision {uk: i + $base, item_uk: i + $base}) RETURN count(r) AS created",
);

pub const HARNESS_ITEM_PLANT: Query = write(
    "harness_item_plant",
    "CREATE (i:KnowledgeItem {uk: $uk, agent: $agent, kind: $kind, key: $key, \
     latest_revision: $latest, active_revision: $revision, active_sha256: $sha256, \
     updated_at: $now}) RETURN i.uk AS uk",
);

pub const HARNESS_ACTIVE_EDGE_PLANT: Query = write(
    "harness_active_edge_plant",
    "MATCH (i:KnowledgeItem {uk: $uk}) MATCH (r:KnowledgeRevision {uk: $revision_uk}) \
     CREATE (i)-[:ACTIVE]->(r) RETURN i.uk AS uk",
);

/// Rewrites the active properties of an item (a Null parameter removes the property).
pub const HARNESS_ITEM_SET_ACTIVE: Query = write(
    "harness_item_set_active",
    "MATCH (i:KnowledgeItem {uk: $uk}) SET i.active_revision = $revision, \
     i.active_sha256 = $sha256 RETURN i.uk AS uk",
);

pub const HARNESS_ACTIVE_EDGES: Query = read(
    "harness_active_edges",
    "MATCH (i:KnowledgeItem {uk: $uk})-[:ACTIVE]->(r:KnowledgeRevision) \
     RETURN r.revision AS revision ORDER BY revision",
);

pub const HARNESS_REVISION_ITEM: Query = read(
    "harness_revision_item",
    "MATCH (r:KnowledgeRevision {uk: $revision_uk})-[:REVISION_OF]->(i:KnowledgeItem) \
     RETURN i.uk AS uk ORDER BY uk",
);

pub const HARNESS_REVISION_REFERENCES: Query = read(
    "harness_revision_references",
    "MATCH (r:KnowledgeRevision {uk: $revision_uk})-[f:REFERS_TO]->(t:KnowledgeItem) \
     RETURN f.rel AS rel, t.kind AS kind, t.key AS key ORDER BY rel, kind, key",
);

pub const HARNESS_FAILURES: Query = read(
    "harness_failures",
    "MATCH (f:Failure) RETURN f.failure_id AS failure_id, f.kind AS kind, f.key AS key, \
     f.reason AS reason ORDER BY key",
);

pub const HARNESS_TURN_READ: Query = read(
    "harness_turn_read",
    "MATCH (t:Turn {turn_id: $turn_id}) RETURN t.pins AS pins, t.pins_digest AS pins_digest, \
     t.knowledge_snapshot AS knowledge_snapshot, \
     t.recall_pins AS recall_pins, t.recall_digest AS recall_digest",
);

/// A `:TacSetting` written without reading its key first (a second one when it exists).
pub const HARNESS_TAC_SETTING_PLANT: Query = write(
    "harness_tac_setting_plant",
    "CREATE (s:TacSetting {key: $key, value: $value, updated_at: $now}) RETURN s.key AS key",
);

// ---------------------------------------------------------------------------
// Image database (plan 04, spec-mãe §4.3, desenho 03b §7). Only `image_db.rs`
// and the test harness use these. Labels cannot be parameters (SPEC §10.5.5),
// so there is one CREATE per kind, generated from a single template. Each one
// writes the item, its active revision, ACTIVE and REVISION_OF in a single path
// pattern: an image database has no property index, so a MATCH on the item
// `uk` would scan the label once per item. REFERS_TO edges never travel.

macro_rules! image_create_revision {
    ($label:literal) => {
        concat!(
            "CREATE (i:KnowledgeItem {uk: $item_uk, agent: $agent, kind: $kind, key: $key, ",
            "latest_revision: $revision, active_revision: $revision, active_sha256: $sha256, ",
            "updated_at: $created_at})-[:ACTIVE]->(r:",
            $label,
            ":KnowledgeRevision {uk: $uk, item_uk: $item_uk, agent: $agent, kind: $kind, ",
            "key: $key, revision: $revision, content: $content, meta: $meta, bytes: $bytes, ",
            "sha256: $sha256, origin: $origin, created_at: $created_at})-[:REVISION_OF]->(i) ",
            "RETURN r.uk AS uk"
        )
    };
}

pub const IMAGE_CREATE_REVISION_PERSONA: Query = write(
    "image_create_revision_persona",
    image_create_revision!("AgentPersona"),
);
pub const IMAGE_CREATE_REVISION_HEARTBEAT: Query = write(
    "image_create_revision_heartbeat",
    image_create_revision!("AgentHeartbeat"),
);
pub const IMAGE_CREATE_REVISION_TOOL: Query = write(
    "image_create_revision_tool",
    image_create_revision!("AgentTool"),
);
pub const IMAGE_CREATE_REVISION_SUBAGENT: Query = write(
    "image_create_revision_subagent",
    image_create_revision!("SubagentProfile"),
);
pub const IMAGE_CREATE_REVISION_SKILL: Query = write(
    "image_create_revision_skill",
    image_create_revision!("Skill"),
);
pub const IMAGE_CREATE_REVISION_COMMAND: Query = write(
    "image_create_revision_command",
    image_create_revision!("Command"),
);
pub const IMAGE_CREATE_REVISION_TRAINING: Query = write(
    "image_create_revision_training",
    image_create_revision!("AgentTraining"),
);
/// `:ModelProfile` enters the image allowlist in plan 02 (spec S2a §4.6).
pub const IMAGE_CREATE_REVISION_MODEL: Query = write(
    "image_create_revision_model",
    image_create_revision!("ModelProfile"),
);
/// `:ModelRoute` never enters the allowlist: an image database that has it is refused on load.
/// The query exists so the tests can build such a hostile image (plan 02).
pub const IMAGE_CREATE_REVISION_ROUTE: Query = write(
    "image_create_revision_route",
    image_create_revision!("ModelRoute"),
);

/// Distinct labels of every node, sorted. `$limit` bounds the answer: the
/// caller asks for one more than the allowlist size, which is enough to see
/// a label outside it.
pub const IMAGE_DISTINCT_LABELS: Query = read(
    "image_distinct_labels",
    "MATCH (n) UNWIND labels(n) AS label \
     RETURN DISTINCT label AS label ORDER BY label LIMIT $limit",
);

/// One page of items after `$after` (by `uk`), each joined to its revision by
/// the ACTIVE edge. `LIMIT` bounds the items before the join, so both rows of
/// an item with two ACTIVE edges come in the same page; an item without one
/// yields nulls for the `r.*` columns.
pub const IMAGE_ACTIVE_PAGE: Query = read(
    "image_active_page",
    "MATCH (i:KnowledgeItem) WHERE i.uk > $after \
     WITH i ORDER BY i.uk LIMIT $limit \
     OPTIONAL MATCH (i)-[:ACTIVE]->(r:KnowledgeRevision) \
     RETURN i.uk AS uk, i.active_revision AS active_revision, i.active_sha256 AS active_sha256, \
     labels(r) AS labels, r.item_uk AS item_uk, r.agent AS agent, r.kind AS kind, r.key AS key, \
     r.revision AS revision, r.content AS content, r.meta AS meta, r.bytes AS bytes, \
     r.sha256 AS sha256, r.origin AS origin, r.created_at AS created_at ORDER BY uk",
);

/// Number of `:KnowledgeItem` nodes. `IMAGE_ACTIVE_PAGE` skips an item whose
/// `uk` repeats the last one of the previous page, and one whose `uk` is
/// missing, empty or not a string, so the reader compares this count with the
/// items it read, in the same read transaction.
pub const IMAGE_ITEM_COUNT: Query = read(
    "image_item_count",
    "MATCH (i:KnowledgeItem) RETURN count(i) AS count",
);

/// Harness only: plants a node with a label outside the image allowlist.
pub const HARNESS_IMAGE_PLANT_AGENT_MEMORY: Query = write(
    "harness_image_plant_agent_memory",
    "CREATE (m:AgentMemory {uk: $uk, value: $value}) RETURN m.uk AS uk",
);

/// Harness only: plants a bare `:KnowledgeItem` (no ACTIVE edge) with the given
/// `uk`, which may be a string, an integer or Null (no `uk` at all).
pub const HARNESS_IMAGE_PLANT_ITEM: Query = write(
    "harness_image_plant_item",
    "CREATE (i:KnowledgeItem {uk: $uk}) RETURN count(i) AS created",
);

/// Harness only: adds a label outside the image allowlist to every revision.
pub const HARNESS_IMAGE_LABEL_REVISIONS_AGENT_MEMORY: Query = write(
    "harness_image_label_revisions_agent_memory",
    "MATCH (r:KnowledgeRevision) SET r:AgentMemory RETURN count(r) AS labelled",
);

/// Bridge database (`bridge_db`): insert or replace one record by key. One row; two rows mean
/// two nodes share the key.
pub const BRIDGE_RECORD_PUT: Query = write(
    "bridge_record_put",
    "MERGE (r:BridgeRecord {uk: $uk}) SET r.kind = $kind, r.doc = $doc RETURN r.uk AS uk",
);

/// Bridge database: removes the record with this key, when there is one.
pub const BRIDGE_RECORD_DELETE: Query = write(
    "bridge_record_delete",
    "MATCH (r:BridgeRecord {uk: $uk}) DELETE r RETURN $uk AS uk",
);

/// Bridge database: one page of records after `$after`, in key order.
pub const BRIDGE_RECORDS_PAGE: Query = read(
    "bridge_records_page",
    "MATCH (r:BridgeRecord) WHERE r.uk > $after \
     RETURN r.uk AS uk, r.kind AS kind, r.doc AS doc ORDER BY uk LIMIT $limit",
);

/// Every query of the crate. `tests/static_queries.rs` checks that each
/// `pub const … : Query` of this file is listed exactly once.
pub const CATALOG: &[&Query] = &[
    &SCHEMA_CREATE,
    &SCHEMA_READ,
    &SCHEMA_SET_CAPABILITIES,
    &PROBE_LABEL_PREDICATE,
    &OPERATION_BY_ID,
    &OPERATION_CREATE,
    &FAILURE_CREATE,
    &REVISION_CREATE_PERSONA,
    &REVISION_CREATE_HEARTBEAT,
    &REVISION_CREATE_TOOL,
    &REVISION_CREATE_SUBAGENT,
    &REVISION_CREATE_SKILL,
    &REVISION_CREATE_COMMAND,
    &REVISION_CREATE_TRAINING,
    &REVISION_CREATE_MODEL,
    &REVISION_CREATE_ROUTE,
    &REVISION_BY_UK,
    &REVISION_SUMMARIES,
    &ITEM_BY_UK,
    &ITEM_ACTIVE_TARGET,
    &ITEM_CREATE,
    &ITEM_ACTIVE_UNLINK,
    &ITEM_ACTIVE_LINK,
    &ITEM_ACTIVE_PAGE,
    &REFERENCE_CREATE,
    &REFERENCES_PENDING,
    &LEARNING_BY_ID,
    &LEARNING_CREATE,
    &LEARNING_SEARCH_STRICT,
    &LEARNING_SEARCH_LOOSE,
    &LEARNING_SEARCH_PREFIX,
    &LEARNING_SEARCH_FUZZY,
    &TAC_SETTING_GET,
    &TAC_SETTING_UPSERT,
    &SESSION_BY_ID,
    &SESSION_CREATE,
    &SESSION_ADVANCE,
    &SESSION_NEXT_ORDINAL,
    &SESSIONS_BUSY,
    &SESSIONS_PAGE,
    &SESSION_FIRST_MESSAGE,
    &EVENT_BY_UK,
    &EVENT_APPEND,
    &EVENTS_AFTER,
    &INBOX_BY_UK,
    &INBOX_TEXT_BY_UK,
    &INBOX_CREATE,
    &INBOX_PENDING,
    &INBOX_PENDING_SESSIONS,
    &INBOX_CONSUME,
    &INBOX_BY_MESSAGE,
    &TURN_BY_ID,
    &TURN_CREATE,
    &TURN_UPDATE,
    &TURN_SEARCH_STRICT,
    &GRANT_BY_ID,
    &GRANT_CREATE,
    &OUTBOX_BY_ID,
    &OUTBOX_CREATE,
    &OUTBOX_PENDING,
    &OUTBOX_MARK_APPLIED,
    &HARNESS_SET_SCHEMA_VERSION,
    &HARNESS_FILL,
    &HARNESS_COUNT_LABEL,
    &HARNESS_COUNT_LEARNING,
    &HARNESS_LEARNING_TEXTS,
    &HARNESS_SEMANTICS,
    &HARNESS_MERGE_NUMBER,
    &HARNESS_COUNT_NUMBERS,
    &HARNESS_WRITE_PROBE,
    &HARNESS_FILL_ITEMS,
    &HARNESS_FILL_REVISIONS,
    &HARNESS_ITEM_PLANT,
    &HARNESS_ACTIVE_EDGE_PLANT,
    &HARNESS_ITEM_SET_ACTIVE,
    &HARNESS_ACTIVE_EDGES,
    &HARNESS_REVISION_ITEM,
    &HARNESS_REVISION_REFERENCES,
    &HARNESS_FAILURES,
    &HARNESS_TURN_READ,
    &HARNESS_TAC_SETTING_PLANT,
    &IMAGE_CREATE_REVISION_PERSONA,
    &IMAGE_CREATE_REVISION_HEARTBEAT,
    &IMAGE_CREATE_REVISION_TOOL,
    &IMAGE_CREATE_REVISION_SUBAGENT,
    &IMAGE_CREATE_REVISION_SKILL,
    &IMAGE_CREATE_REVISION_COMMAND,
    &IMAGE_CREATE_REVISION_TRAINING,
    &IMAGE_CREATE_REVISION_MODEL,
    &IMAGE_CREATE_REVISION_ROUTE,
    &IMAGE_DISTINCT_LABELS,
    &IMAGE_ACTIVE_PAGE,
    &IMAGE_ITEM_COUNT,
    &HARNESS_IMAGE_PLANT_AGENT_MEMORY,
    &HARNESS_IMAGE_PLANT_ITEM,
    &HARNESS_IMAGE_LABEL_REVISIONS_AGENT_MEMORY,
    &BRIDGE_RECORD_PUT,
    &BRIDGE_RECORD_DELETE,
    &BRIDGE_RECORDS_PAGE,
];

/// The create query of each kind (labels cannot be parameters, SPEC §10.5.5).
pub fn revision_create(kind: xt_domain::knowledge::Kind) -> &'static Query {
    use xt_domain::knowledge::Kind;
    match kind {
        Kind::Persona => &REVISION_CREATE_PERSONA,
        Kind::Heartbeat => &REVISION_CREATE_HEARTBEAT,
        Kind::Tool => &REVISION_CREATE_TOOL,
        Kind::Subagent => &REVISION_CREATE_SUBAGENT,
        Kind::Skill => &REVISION_CREATE_SKILL,
        Kind::Command => &REVISION_CREATE_COMMAND,
        Kind::Training => &REVISION_CREATE_TRAINING,
        Kind::Model => &REVISION_CREATE_MODEL,
        Kind::Route => &REVISION_CREATE_ROUTE,
    }
}
