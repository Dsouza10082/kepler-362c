//! Index declarations versioned in code (SPEC §10.3.3 and §10.3.3.1, spec-mãe §4.2).

use serde_json::{Value, json};

use crate::schema::Role;

pub const LEARNING_TEXT: &str = "learning_text";
pub const SESSION_TURN_TEXT: &str = "session_turn_text";
/// The declaration used by the property-index probe (spec-mãe §11.4).
pub const PROBE_PROPERTY_INDEX: &str = "knowledge_storage_op";

/// One full-text index of SPEC §10.3.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FtsIndex {
    pub role: Role,
    pub name: &'static str,
    pub scope: &'static str,
    /// (property, weight); weight 1 when `None`.
    pub fields: &'static [(&'static str, Option<u32>)],
    pub analyzer: &'static str,
    pub language: Option<&'static str>,
    pub stop_words: bool,
    pub accent_fold: bool,
}

/// One property index of SPEC §10.3.3.1 and desenho 03b §3 (only created when
/// the probe says `supported`). `unique` makes the engine refuse a second node
/// with the same value (`UNIQUE_VIOLATION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropertyIndex {
    pub role: Role,
    pub name: &'static str,
    pub scope: &'static str,
    pub property: &'static str,
    pub unique: bool,
}

pub const FTS_INDEXES: [FtsIndex; 6] = [
    FtsIndex {
        role: Role::Knowledge,
        name: "knowledge_chunks_text",
        scope: "KnowledgeChunk",
        fields: &[("title", Some(2)), ("content", None)],
        analyzer: "snowball-v1",
        language: Some("pt"),
        stop_words: true,
        accent_fold: true,
    },
    FtsIndex {
        role: Role::Knowledge,
        name: "agent_memory_text",
        scope: "AgentMemory",
        fields: &[("value", None)],
        analyzer: "snowball-v1",
        language: Some("pt"),
        stop_words: false,
        accent_fold: true,
    },
    FtsIndex {
        role: Role::Knowledge,
        name: LEARNING_TEXT,
        scope: "Learning",
        fields: &[("summary", Some(2)), ("detail", None)],
        analyzer: "snowball-v1",
        language: Some("pt"),
        stop_words: false,
        accent_fold: true,
    },
    FtsIndex {
        role: Role::Knowledge,
        name: "failure_text",
        scope: "Failure",
        fields: &[("summary", Some(2)), ("detail", None)],
        analyzer: "snowball-v1",
        language: Some("pt"),
        stop_words: false,
        accent_fold: true,
    },
    FtsIndex {
        role: Role::Knowledge,
        name: "repo_symbol_text",
        scope: "RepoSymbol",
        fields: &[("name", Some(2)), ("signature", None)],
        analyzer: "neutral-v1",
        language: None,
        stop_words: false,
        accent_fold: false,
    },
    FtsIndex {
        role: Role::Sessions,
        name: SESSION_TURN_TEXT,
        scope: "Turn",
        fields: &[("user_text", None), ("final_text", None)],
        analyzer: "snowball-v1",
        language: Some("pt"),
        stop_words: false,
        accent_fold: true,
    },
];

const fn unique(
    role: Role,
    name: &'static str,
    scope: &'static str,
    property: &'static str,
) -> PropertyIndex {
    PropertyIndex {
        role,
        name,
        scope,
        property,
        unique: true,
    }
}

const fn non_unique(
    role: Role,
    name: &'static str,
    scope: &'static str,
    property: &'static str,
) -> PropertyIndex {
    PropertyIndex {
        role,
        name,
        scope,
        property,
        unique: false,
    }
}

/// SPEC §10.3.3.1 without `agent_training_uk` (D14), plus spec-mãe §4.2, index §4.10
/// and desenho 03b §3. The first entry is the probe.
pub const PROPERTY_INDEXES: [PropertyIndex; 18] = [
    unique(
        Role::Knowledge,
        PROBE_PROPERTY_INDEX,
        "StorageOperation",
        "op_id",
    ),
    unique(
        Role::Knowledge,
        "knowledge_revision_uk",
        "KnowledgeRevision",
        "uk",
    ),
    unique(Role::Knowledge, "knowledge_item_uk", "KnowledgeItem", "uk"),
    non_unique(
        Role::Knowledge,
        "knowledge_revision_item",
        "KnowledgeRevision",
        "item_uk",
    ),
    unique(Role::Knowledge, "agent_memory_uk", "AgentMemory", "uk"),
    unique(
        Role::Knowledge,
        "knowledge_chunk_id",
        "KnowledgeChunk",
        "chunk_id",
    ),
    unique(
        Role::Knowledge,
        "knowledge_embedding_uk",
        "KnowledgeEmbedding",
        "uk",
    ),
    unique(Role::Knowledge, "tac_setting_key", "TacSetting", "key"),
    unique(Role::Knowledge, "agent_setting_key", "AgentSetting", "key"),
    unique(Role::Knowledge, "learning_id", "Learning", "learning_id"),
    unique(Role::Sessions, "session_id", "Session", "session_id"),
    unique(
        Role::Sessions,
        "session_event_id",
        "SessionEvent",
        "event_id",
    ),
    unique(Role::Sessions, "session_event_uk", "SessionEvent", "uk"),
    unique(Role::Sessions, "session_inbox_uk", "SessionInbox", "uk"),
    unique(Role::Sessions, "turn_id", "Turn", "turn_id"),
    unique(
        Role::Sessions,
        "approval_grant_id",
        "ApprovalGrant",
        "grant_id",
    ),
    unique(
        Role::Sessions,
        "knowledge_outbox_op",
        "KnowledgeOutbox",
        "op_id",
    ),
    unique(
        Role::Sessions,
        "sessions_storage_op",
        "StorageOperation",
        "op_id",
    ),
];

impl FtsIndex {
    /// The declaration in the format of `tacdb index create` (OPERATIONS.md §5.8).
    pub fn declaration(&self) -> Value {
        let fields: Vec<Value> = self
            .fields
            .iter()
            .map(|(property, weight)| match weight {
                Some(weight) => json!({"property": property, "weight": weight}),
                None => json!({"property": property}),
            })
            .collect();
        let mut declaration = json!({
            "name": self.name,
            "entity": "node",
            "scope": self.scope,
            "fields": fields,
            "analyzer": self.analyzer,
        });
        let object = declaration.as_object_mut().expect("object");
        if let Some(language) = self.language {
            object.insert("language".into(), json!(language));
        }
        if self.stop_words {
            object.insert("stop_words".into(), json!(true));
        }
        if self.accent_fold {
            object.insert("accent_fold".into(), json!(true));
        }
        declaration
    }
}

impl PropertyIndex {
    /// The declaration in the format of `tacdb index create` with `"kind": "property"`.
    pub fn declaration(&self) -> Value {
        json!({
            "name": self.name,
            "kind": "property",
            "entity": "node",
            "scope": self.scope,
            "property": self.property,
            "unique": self.unique,
        })
    }
}

pub fn fts_for(role: Role) -> impl Iterator<Item = &'static FtsIndex> {
    FTS_INDEXES.iter().filter(move |index| index.role == role)
}

pub fn properties_for(role: Role) -> impl Iterator<Item = &'static PropertyIndex> {
    PROPERTY_INDEXES
        .iter()
        .filter(move |index| index.role == role)
}
