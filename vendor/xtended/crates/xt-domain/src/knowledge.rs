//! Definitional knowledge (spec-mãe §4.2): kinds, keys, meta schemas, sealing and pins.

use std::fmt;
use std::str::FromStr;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use unicode_normalization::is_nfc;

use crate::error::DomainError;
use crate::ids::{AgentId, OpId};
use crate::model::{ModelMeta, RouteMeta, TaskClass, is_reserved_model_key};
use crate::uk::{UNIT_SEP, rev20};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Persona,
    Heartbeat,
    Tool,
    Subagent,
    Skill,
    Command,
    Training,
    /// model/<key> (spec S2a §4.1). Model and Route come last: the declaration order is the Ord.
    Model,
    /// route/<class> (spec S2a §4.3).
    Route,
}

impl Kind {
    pub const ALL: [Kind; 9] = [
        Kind::Persona,
        Kind::Heartbeat,
        Kind::Tool,
        Kind::Subagent,
        Kind::Skill,
        Kind::Command,
        Kind::Training,
        Kind::Model,
        Kind::Route,
    ];

    /// Kinds that may go into a .xtimg: ALL without Route (spec §4.6).
    pub const IMAGE: [Kind; 8] = [
        Kind::Persona,
        Kind::Heartbeat,
        Kind::Tool,
        Kind::Subagent,
        Kind::Skill,
        Kind::Command,
        Kind::Training,
        Kind::Model,
    ];

    pub fn in_image(self) -> bool {
        Kind::IMAGE.contains(&self)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Persona => "persona",
            Kind::Heartbeat => "heartbeat",
            Kind::Tool => "tool",
            Kind::Subagent => "subagent",
            Kind::Skill => "skill",
            Kind::Command => "command",
            Kind::Training => "training",
            Kind::Model => "model",
            Kind::Route => "route",
        }
    }

    /// The tacdb label of the revision node.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Persona => "AgentPersona",
            Kind::Heartbeat => "AgentHeartbeat",
            Kind::Tool => "AgentTool",
            Kind::Subagent => "SubagentProfile",
            Kind::Skill => "Skill",
            Kind::Command => "Command",
            Kind::Training => "AgentTraining",
            Kind::Model => "ModelProfile",
            Kind::Route => "ModelRoute",
        }
    }

    pub fn from_label(label: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.label() == label)
    }

    pub fn parse(s: &str) -> Result<Kind, DomainError> {
        Kind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or_else(|| DomainError::InvalidKind(s.to_owned()))
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const REVISION_LABEL: &str = "KnowledgeRevision";
/// One node per `(agent, kind, key)` (desenho 03b §3).
pub const ITEM_LABEL: &str = "KnowledgeItem";
/// Fits one 256 KiB frame with meta and params.
pub const MAX_CONTENT_BYTES: usize = 196_608;
pub const MAX_KEY_BYTES: usize = 128;
pub const DEFAULT_PERSONA_KEY: &str = "build";
pub const SYSTEM_PROMPT_KEY: &str = "system_prompt";
/// Items the open reads and whose key conflict degrades the knowledge (desenho 03b §5).
pub const REQUIRED_ITEMS: [(Kind, &str); 2] = [
    (Kind::Persona, DEFAULT_PERSONA_KEY),
    (Kind::Training, SYSTEM_PROMPT_KEY),
];
/// `command.agent` with this prefix points to `subagent/<rest>`; any other value to `persona/<value>`.
pub const SUBAGENT_PREFIX: &str = "subagent:";

/// Where a revision came from. Text form: `user`, `image:{id}` (id may be empty),
/// `learning:{op_id}`, `mcp:{server}@{version}` (server non-empty without '@', version non-empty),
/// `probe:{op_id}` (a revision written by `agent model probe`, spec S2a §4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Image(String),
    User,
    Learning(OpId),
    Mcp { server: String, version: String },
    Probe(OpId),
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Origin::Image(id) => write!(f, "image:{id}"),
            Origin::User => f.write_str("user"),
            Origin::Learning(op_id) => write!(f, "learning:{op_id}"),
            Origin::Mcp { server, version } => write!(f, "mcp:{server}@{version}"),
            Origin::Probe(op_id) => write!(f, "probe:{op_id}"),
        }
    }
}

impl FromStr for Origin {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || DomainError::InvalidOrigin(s.to_owned());
        if s == "user" {
            return Ok(Origin::User);
        }
        if let Some(id) = s.strip_prefix("image:") {
            // An empty id is accepted: Display cannot fail, so `Image("")` must parse back.
            return Ok(Origin::Image(id.to_owned()));
        }
        if let Some(op) = s.strip_prefix("learning:") {
            return op
                .parse::<OpId>()
                .map(Origin::Learning)
                .map_err(|_| invalid());
        }
        if let Some(op) = s.strip_prefix("probe:") {
            return op.parse::<OpId>().map(Origin::Probe).map_err(|_| invalid());
        }
        if let Some(rest) = s.strip_prefix("mcp:") {
            // The server never contains '@'; the version may.
            let (server, version) = rest.split_once('@').ok_or_else(invalid)?;
            if server.is_empty() || version.is_empty() {
                return Err(invalid());
            }
            return Ok(Origin::Mcp {
                server: server.to_owned(),
                version: version.to_owned(),
            });
        }
        Err(invalid())
    }
}

/// 1..=128 bytes, NFC, no control characters (so U+001F never reaches a uk).
pub fn validate_key(key: &str) -> Result<(), DomainError> {
    let ok = !key.is_empty()
        && key.len() <= MAX_KEY_BYTES
        && is_nfc(key)
        && !key.chars().any(char::is_control);
    if ok {
        Ok(())
    } else {
        Err(DomainError::InvalidKey(key.to_owned()))
    }
}

/// Requires the field to be present even when its type is `Option` (`null` is allowed).
pub(crate) fn required<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum PersonaMode {
    Primary,
    General,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct PersonaMeta {
    mode: PersonaMode,
    display_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct TrainingMeta {
    #[serde(deserialize_with = "required")]
    profile: Option<String>,
    #[serde(deserialize_with = "required")]
    model_selector: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct ToolMeta {
    impl_id: String,
    contract_version: u32,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct SubagentMeta {
    capabilities: Vec<String>,
    max_parallel: u8,
    max_depth: u8,
    #[serde(deserialize_with = "required")]
    model_route: Option<String>,
    #[serde(default)]
    tools: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct HeartbeatMeta {
    enabled: bool,
    interval_s: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct SkillMeta {
    description: String,
    #[serde(default)]
    tools: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct CommandArg {
    name: String,
    required: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct CommandMeta {
    args: Vec<CommandArg>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    skill: Option<String>,
}

fn invalid_meta(kind: Kind, reason: String) -> DomainError {
    DomainError::InvalidMeta {
        kind: kind.as_str().to_owned(),
        reason,
    }
}

fn check_as<T: serde::de::DeserializeOwned>(
    kind: Kind,
    meta: &serde_json::Value,
) -> Result<T, DomainError> {
    serde_json::from_value::<T>(meta.clone()).map_err(|e| invalid_meta(kind, e.to_string()))
}

/// Validates `meta` against the schema of `kind` (spec-mãe §4.2.1). Unknown fields are refused;
/// the reference fields are validated by [`references`]. Key-independent (S1 signature kept): for
/// Model it accepts the union of the full and the reserved-key shapes; for Route it checks only
/// the meta shape.
pub fn validate_meta(kind: Kind, meta: &serde_json::Value) -> Result<(), DomainError> {
    references(kind, meta).map(|_| ())
}

/// validate_meta plus the key rules: reserved model keys (spec §4.5) and route key = a TaskClass (§4.3).
/// RevisionDraft::seal and SealedRevision::verify call this one, so every write path applies it.
pub fn validate_item_meta(
    kind: Kind,
    key: &str,
    meta: &serde_json::Value,
) -> Result<(), DomainError> {
    validate_meta(kind, meta)?;
    match kind {
        Kind::Model => ModelMeta::from_value(key, meta).map(|_| ()),
        Kind::Route => TaskClass::parse(key).map(|_| ()),
        _ => Ok(()),
    }
}

/// The item rules that do not fit in the meta: a route revision has empty content (spec §4.3).
fn validate_content(kind: Kind, content: &str) -> Result<(), DomainError> {
    if kind == Kind::Route && !content.is_empty() {
        return Err(invalid_meta(kind, "route content must be empty".to_owned()));
    }
    Ok(())
}

/// A knowledge item, by kind and key.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct KnowledgeRef {
    pub kind: Kind,
    pub key: String,
}

/// The `rel` of a `REFERS_TO` edge. The declaration order is the sort order.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RefRel {
    UsesTool,
    RunsAs,
    ExpandsSkill,
    ForProfile,
    /// route/<class> → model/<key> (spec S2a §4.3). Last: the declaration order is the Ord.
    RoutesTo,
}

impl RefRel {
    pub const ALL: [RefRel; 5] = [
        RefRel::UsesTool,
        RefRel::RunsAs,
        RefRel::ExpandsSkill,
        RefRel::ForProfile,
        RefRel::RoutesTo,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            RefRel::UsesTool => "uses_tool",
            RefRel::RunsAs => "runs_as",
            RefRel::ExpandsSkill => "expands_skill",
            RefRel::ForProfile => "for_profile",
            RefRel::RoutesTo => "routes_to",
        }
    }
}

/// One `REFERS_TO {rel}` edge from a revision to the item it names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Reference {
    pub rel: RefRel,
    pub target: KnowledgeRef,
}

/// Collects the references of a meta, checking each target key.
struct RefCollector {
    kind: Kind,
    refs: Vec<Reference>,
}

impl RefCollector {
    fn push(
        &mut self,
        field: &str,
        value: &str,
        rel: RefRel,
        target: Kind,
        key: &str,
    ) -> Result<(), DomainError> {
        validate_key(key)
            .map_err(|_| invalid_meta(self.kind, format!("{field}: invalid key {value}")))?;
        self.refs.push(Reference {
            rel,
            target: KnowledgeRef {
                kind: target,
                key: key.to_owned(),
            },
        });
        Ok(())
    }

    fn tools(&mut self, tools: &[String]) -> Result<(), DomainError> {
        let mut seen = std::collections::BTreeSet::new();
        for tool in tools {
            if !seen.insert(tool.as_str()) {
                return Err(invalid_meta(self.kind, format!("tools: repeated {tool}")));
            }
            self.push("tools", tool, RefRel::UsesTool, Kind::Tool, tool)?;
        }
        Ok(())
    }
}

/// `REFERS_TO` edges declared by a meta (spec-mãe §4.2.1): validated keys, sorted, no repeats.
/// Validates the whole meta against the schema of `kind`.
pub fn references(kind: Kind, meta: &serde_json::Value) -> Result<Vec<Reference>, DomainError> {
    if !meta.is_object() {
        return Err(invalid_meta(kind, "meta must be a JSON object".to_owned()));
    }
    let mut refs = RefCollector {
        kind,
        refs: Vec::new(),
    };
    match kind {
        Kind::Persona => {
            check_as::<PersonaMeta>(kind, meta)?;
        }
        Kind::Tool => {
            check_as::<ToolMeta>(kind, meta)?;
        }
        Kind::Heartbeat => {
            check_as::<HeartbeatMeta>(kind, meta)?;
        }
        Kind::Training => {
            let training = check_as::<TrainingMeta>(kind, meta)?;
            if let Some(profile) = &training.profile {
                refs.push(
                    "profile",
                    profile,
                    RefRel::ForProfile,
                    Kind::Persona,
                    profile,
                )?;
            }
        }
        Kind::Subagent => {
            let subagent = check_as::<SubagentMeta>(kind, meta)?;
            refs.tools(&subagent.tools)?;
        }
        Kind::Skill => {
            let skill = check_as::<SkillMeta>(kind, meta)?;
            refs.tools(&skill.tools)?;
        }
        Kind::Command => {
            let command = check_as::<CommandMeta>(kind, meta)?;
            if let Some(agent) = &command.agent {
                match agent.strip_prefix(SUBAGENT_PREFIX) {
                    Some(rest) => {
                        refs.push("agent", agent, RefRel::RunsAs, Kind::Subagent, rest)?
                    }
                    None => refs.push("agent", agent, RefRel::RunsAs, Kind::Persona, agent)?,
                }
            }
            if let Some(skill) = &command.skill {
                refs.push("skill", skill, RefRel::ExpandsSkill, Kind::Skill, skill)?;
            }
        }
        Kind::Model => ModelMeta::validate_any(meta)?,
        Kind::Route => {
            // A reserved key always resolves and never becomes a pending reference (spec §4.3).
            if let Some(target) = RouteMeta::parse(meta)?.model
                && !is_reserved_model_key(&target)
            {
                refs.push("model", &target, RefRel::RoutesTo, Kind::Model, &target)?;
            }
        }
    }
    let mut refs = refs.refs;
    refs.sort();
    Ok(refs)
}

/// RFC 8785 (JCS) canonical form.
///
/// JCS writes every number as an IEEE 754 double, so serde_jcs refuses integers above
/// 2^53 in magnitude that do not survive the round trip through f64; those values
/// return `NotCanonical` instead of a silently rounded form.
pub fn canonical_json(value: &serde_json::Value) -> Result<String, DomainError> {
    serde_jcs::to_string(value).map_err(|e| DomainError::NotCanonical(e.to_string()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Lowercase hex of sha256(content bytes ++ meta_jcs bytes).
pub fn revision_sha256(content: &str, meta_jcs: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hasher.update(meta_jcs.as_bytes());
    hex::encode(hasher.finalize())
}

#[derive(Debug, Clone, PartialEq)]
pub struct RevisionDraft {
    pub kind: Kind,
    pub key: String,
    pub content: String,
    pub meta: serde_json::Value,
    pub origin: Origin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedRevision {
    pub kind: Kind,
    pub key: String,
    pub content: String,
    pub meta_jcs: String,
    pub bytes: u64,
    pub sha256: String,
    pub origin: Origin,
}

fn check_size(content: &str) -> Result<u64, DomainError> {
    let bytes = content.len() as u64;
    if content.len() > MAX_CONTENT_BYTES {
        Err(DomainError::ContentTooLarge { bytes })
    } else {
        Ok(bytes)
    }
}

impl RevisionDraft {
    /// Validates key, meta and size; computes `meta_jcs`, `bytes` and `sha256`.
    pub fn seal(self) -> Result<SealedRevision, DomainError> {
        validate_key(&self.key)?;
        validate_item_meta(self.kind, &self.key, &self.meta)?;
        validate_content(self.kind, &self.content)?;
        let bytes = check_size(&self.content)?;
        let meta_jcs = canonical_json(&self.meta)?;
        let sha256 = revision_sha256(&self.content, &meta_jcs);
        Ok(SealedRevision {
            kind: self.kind,
            key: self.key,
            content: self.content,
            meta_jcs,
            bytes,
            sha256,
            origin: self.origin,
        })
    }
}

impl SealedRevision {
    /// The `REFERS_TO` edges declared by `meta_jcs` (see [`references`]).
    pub fn references(&self) -> Result<Vec<Reference>, DomainError> {
        references(self.kind, &self.parse_meta()?)
    }

    fn parse_meta(&self) -> Result<serde_json::Value, DomainError> {
        serde_json::from_str(&self.meta_jcs)
            .map_err(|e| DomainError::Integrity(format!("meta is not JSON: {e}")))
    }

    /// Recomputes `bytes` and `sha256`, revalidates key and meta, and checks that `meta_jcs` is canonical.
    pub fn verify(&self) -> Result<(), DomainError> {
        validate_key(&self.key)?;
        let meta = self.parse_meta()?;
        validate_item_meta(self.kind, &self.key, &meta)?;
        validate_content(self.kind, &self.content)?;
        if canonical_json(&meta)? != self.meta_jcs {
            return Err(DomainError::Integrity(
                "meta is not in canonical form".to_owned(),
            ));
        }
        let bytes = check_size(&self.content)?;
        if bytes != self.bytes {
            return Err(DomainError::Integrity(format!(
                "bytes {} != {}",
                self.bytes, bytes
            )));
        }
        let sha256 = revision_sha256(&self.content, &self.meta_jcs);
        if sha256 != self.sha256 {
            return Err(DomainError::Integrity(format!(
                "sha256 {} != {}",
                self.sha256, sha256
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Revision {
    pub agent: AgentId,
    pub kind: Kind,
    pub key: String,
    pub revision: u64,
    pub content: String,
    pub meta_jcs: String,
    pub bytes: u64,
    pub sha256: String,
    pub origin: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RevisionSummary {
    pub revision: u64,
    pub sha256: String,
    pub bytes: u64,
    pub origin: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActivePointer {
    pub kind: Kind,
    pub key: String,
    pub revision: u64,
    pub sha256: String,
}

/// `agent␟kind␟key␟rev20`. `key` must have passed `validate_key` (no control characters).
pub fn revision_uk(agent: &AgentId, kind: Kind, key: &str, revision: u64) -> String {
    format!(
        "{agent}{UNIT_SEP}{kind}{UNIT_SEP}{key}{UNIT_SEP}{}",
        rev20(revision)
    )
}

/// `agent␟kind␟key`, the `uk` of a `:KnowledgeItem`. `key` must have passed `validate_key`.
pub fn item_uk(agent: &AgentId, kind: Kind, key: &str) -> String {
    format!("{agent}{UNIT_SEP}{kind}{UNIT_SEP}{key}")
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct KnowledgePin {
    pub kind: Kind,
    pub key: String,
    pub revision: u64,
    pub sha256: String,
}

impl KnowledgePin {
    /// `kind␟key␟revision␟sha256`, revision in decimal without padding.
    pub fn encode(&self) -> String {
        format!(
            "{}{UNIT_SEP}{}{UNIT_SEP}{}{UNIT_SEP}{}",
            self.kind, self.key, self.revision, self.sha256
        )
    }
}

fn sort_pins(pins: &mut [KnowledgePin]) {
    pins.sort_by(|a, b| (a.kind.as_str(), a.key.as_str()).cmp(&(b.kind.as_str(), b.key.as_str())));
}

/// sha256 hex of `encode()` of the pins sorted by (kind.as_str(), key), joined by '\n'.
pub fn pins_digest(pins: &[KnowledgePin]) -> String {
    let mut sorted = pins.to_vec();
    sort_pins(&mut sorted);
    let joined = sorted
        .iter()
        .map(KnowledgePin::encode)
        .collect::<Vec<_>>()
        .join("\n");
    sha256_hex(joined.as_bytes())
}

/// Digest of what a turn recalled (desenho 03b §6): `""` for an empty list; else the
/// sha256 hex of the entries sorted, deduplicated, joined by '\n'.
pub fn recall_digest(recall_pins: &[String]) -> String {
    if recall_pins.is_empty() {
        return String::new();
    }
    let unique: std::collections::BTreeSet<&str> = recall_pins.iter().map(String::as_str).collect();
    let joined = unique.into_iter().collect::<Vec<_>>().join("\n");
    sha256_hex(joined.as_bytes())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeStatus {
    Ready,
    NoPersona,
    /// A `REQUIRED_ITEMS` entry is blocked by a key conflict.
    Degraded,
}

/// What a turn fixes at its start (desenho 03b §4): the pins of every active item, read in
/// one durable read, without content (`KnowledgeSource::pinned` reads it on demand).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActiveSet {
    /// Sorted by (kind.as_str(), key).
    pub pins: Vec<KnowledgePin>,
    /// `DataStats.snapshot` of that read.
    pub snapshot: u64,
    /// Items of the agent blocked by a key conflict (left out of `pins`), sorted.
    pub blocked: Vec<KnowledgeRef>,
}

impl ActiveSet {
    pub fn get(&self, kind: Kind, key: &str) -> Option<&KnowledgePin> {
        self.pins
            .iter()
            .find(|pin| pin.kind == kind && pin.key == key)
    }

    /// `pins_digest(&self.pins)`.
    pub fn pins_digest(&self) -> String {
        pins_digest(&self.pins)
    }

    /// `Degraded` iff a `REQUIRED_ITEMS` entry is in `blocked`; else `Ready` iff
    /// `persona/build` is pinned; else `NoPersona`.
    pub fn status(&self) -> KnowledgeStatus {
        let required_blocked = self.blocked.iter().any(|item| {
            REQUIRED_ITEMS
                .iter()
                .any(|(kind, key)| item.kind == *kind && item.key == *key)
        });
        if required_blocked {
            KnowledgeStatus::Degraded
        } else if self.get(Kind::Persona, DEFAULT_PERSONA_KEY).is_some() {
            KnowledgeStatus::Ready
        } else {
            KnowledgeStatus::NoPersona
        }
    }
}
