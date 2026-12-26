//! Typed serial JSON requests on an ANKD-capable bridge.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Connection, ConnectionError};
use crate::control::{self, json_object};
use crate::data;
use crate::hello::Codec;

const MAX_CAPABILITY_REPLY_BYTES: u32 = 4096;
const MAX_EVIDENCE_CHOICES: usize = 16;
const MAX_EVIDENCE_SOURCE_BYTES: usize = 2048;
const MAX_CHOICE_PREVIEW_SPANS: usize = 8;
const MAX_CHOICE_PREVIEW_QUOTE_BYTES: usize = 2048;
const TOOL_SEARCH_DEFAULT_LIMIT: usize = 8;
const TOOL_SEARCH_MAX_LIMIT: usize = 64;
const TOOL_SEARCH_MAX_TERMS: usize = 24;
const TOOL_SEARCH_MAX_QUOTE_BYTES: usize = 8 << 10;
const TOOL_SEARCH_MAX_SOURCE_BYTES: u32 = 64 << 10;
const TOOL_SEARCH_VECTORIZER: &str = "tool-terms-v1";
const FIND_TOOL_INTENT_ID: u32 = 19;
/// Maximum UTF-8 bytes in an exact ANKD qualification key.
pub const MAX_ANKD_EVIDENCE_KEY_BYTES: usize = 256;

/// Maximum UTF-8 bytes in an automatic ANKD search question.
pub const MAX_ANKD_SEARCH_QUESTION_BYTES: usize = 2048;
/// Maximum catalog identities in the input to tool discovery.
pub const MAX_ANKD_TOOL_SEARCH_INVENTORY: usize = 256;

/// Local System One configuration for a qualification worker.
#[derive(Clone)]
pub struct AnkdQualificationWorker {
    pub endpoint: String,
    pub bearer_token: Option<String>,
    /// Optional fixed model for the modern Decisions endpoint.
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdQualificationReceipt {
    pub sha256: String,
    pub report: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdQualificationReceiptLookup {
    pub found: bool,
    pub snapshot: u64,
    #[serde(
        default,
        deserialize_with = "data::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub receipt: Option<AnkdQualificationReceipt>,
}

/// One verified excerpt with half-open byte offsets into the original source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdEvidenceSpan {
    pub start: u32,
    pub end: u32,
    pub quote: String,
}

/// Matched excerpts for one qualification, pinned to its receipt digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdEvidence {
    pub key: String,
    pub sha256: String,
    pub spans: Vec<AnkdEvidenceSpan>,
}

/// A verified receipt that can be chosen explicitly after an ambiguous search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdEvidenceChoice {
    pub key: String,
    pub source: String,
    pub sha256: String,
    /// Matching verified excerpts available for preview before choosing the receipt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<AnkdEvidenceSpan>,
    /// The preview omitted one or more matching excerpts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spans_truncated: bool,
}

/// Evidence selected from one durable database snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdEvidenceLookup {
    pub found: bool,
    pub snapshot: u64,
    /// The bridge found competing evidence and returned no selection.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ambiguous: bool,
    /// Candidate receipts in key order. Some conflicts have no selectable receipt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<AnkdEvidenceChoice>,
    /// More candidate receipts matched than fit in the returned list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub choices_truncated: bool,
    #[serde(
        default,
        deserialize_with = "data::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub evidence: Option<AnkdEvidence>,
}

/// One exact tool revision available in the agent's TacInference inventory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdCatalogToolRevision {
    pub id: String,
    pub revision: u64,
}

/// The ANKD retrieval signature bound to a tool qualification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdToolSignature {
    pub tenant_id: u64,
    pub domain_id: u64,
    pub intent_id: u32,
    pub subject_id: u64,
    pub predicate_id: u32,
    pub object_id: u64,
    pub context_id: u64,
    pub answer_type: u16,
    pub ontology_version: u32,
}

/// A tool perspective pinned to its exact qualification receipt. This is
/// the same wire shape accepted as a tool reference by the ANKD planner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdToolEvidence {
    pub knowledge_key: String,
    pub receipt_sha256: String,
    pub signature: AnkdToolSignature,
}

/// A verified excerpt of a tool qualification, with half-open byte offsets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdToolCitation {
    pub start: u32,
    pub end: u32,
    pub quote: String,
    pub stance: AnkdToolCitationStance,
}

/// Tool discovery returns only supporting evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AnkdToolCitationStance {
    Supported,
}

/// A ranked tool revision and the evidence supporting its discovery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdToolSearchCandidate {
    pub id: String,
    pub revision: u64,
    pub name: String,
    pub evidence: AnkdToolEvidence,
    pub source: String,
    pub citations: Vec<AnkdToolCitation>,
    pub matched_terms: Vec<String>,
    pub score: f64,
}

/// Tool discovery from one durable snapshot. A candidate is a suggestion
/// for the caller's tool broker and carries no execution authority.
#[derive(Debug, Clone, PartialEq)]
pub struct AnkdToolSearchResult {
    pub snapshot: u64,
    pub vectorizer: String,
    pub candidates: Vec<AnkdToolSearchCandidate>,
}

#[derive(Serialize)]
struct ToolSearchRequest<'a> {
    tenant_id: String,
    question: &'a str,
    inventory: &'a [AnkdCatalogToolRevision],
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolSearchReply {
    found: bool,
    snapshot: u64,
    tool_search: ToolSearchCandidates,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolSearchCandidates {
    vectorizer: String,
    candidates: Vec<AnkdToolSearchCandidate>,
}

#[derive(Serialize)]
struct LookupRequest<'a> {
    tenant_id: String,
    key: &'a str,
}

#[derive(Serialize)]
struct SearchRequest<'a> {
    tenant_id: String,
    question: &'a str,
}

#[derive(Serialize)]
struct EvidenceRequest<'a> {
    tenant_id: String,
    question: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<&'a str>,
}

#[derive(Serialize)]
struct QualifyRequest<'a> {
    request: &'a Value,
    endpoint: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    bearer_token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capabilities<'a> {
    version: &'a str,
}

#[derive(Serialize)]
struct Empty {}

fn capabilities_end(body: &[u8]) -> Result<bool, &'static str> {
    let report: Capabilities<'_> = json_object(body)?;
    Ok(report.version == "1")
}

fn receipt_end(
    body: &[u8],
    required: bool,
) -> Result<AnkdQualificationReceiptLookup, &'static str> {
    let report: AnkdQualificationReceiptLookup = json_object(body)?;
    if report.found != report.receipt.is_some()
        || required && !report.found
        || report.receipt.as_ref().is_some_and(|receipt| {
            !data::lower_hex(&receipt.sha256, 64) || !receipt.report.is_object()
        })
    {
        return Err("invalid ANKD qualification receipt");
    }
    Ok(report)
}

fn validate_question(question: &str) -> Result<(), ConnectionError> {
    if question.len() > MAX_ANKD_SEARCH_QUESTION_BYTES {
        return Err(ConnectionError::InvalidAnkdArgument(
            "search question exceeds the byte limit",
        ));
    }
    Ok(())
}

fn valid_evidence_key(key: &str) -> bool {
    !key.trim().is_empty() && key.len() <= MAX_ANKD_EVIDENCE_KEY_BYTES
}

fn valid_catalog_tool_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() <= 128
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn valid_catalog_tool_revision(revision: u64) -> bool {
    (1..=i64::MAX as u64).contains(&revision)
}

fn valid_catalog_tool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn tool_search_inventory<'a>(
    tenant_id: u64,
    question: &str,
    inventory: &'a [AnkdCatalogToolRevision],
    limit: Option<usize>,
) -> Result<BTreeMap<&'a str, u64>, ConnectionError> {
    let trimmed = question.trim();
    if tenant_id == 0
        || question.len() > MAX_ANKD_SEARCH_QUESTION_BYTES
        || trimmed
            .strip_suffix('?')
            .unwrap_or(trimmed)
            .trim_end()
            .is_empty()
        || question
            .chars()
            .any(|c| c.is_control() && !c.is_whitespace())
        || inventory.len() > MAX_ANKD_TOOL_SEARCH_INVENTORY
        || limit.is_some_and(|limit| limit > TOOL_SEARCH_MAX_LIMIT)
    {
        return Err(ConnectionError::InvalidAnkdArgument(
            "tool search requires a tenant, question, bounded inventory and limit",
        ));
    }

    let mut allowed = BTreeMap::new();
    for entry in inventory {
        if !valid_catalog_tool_id(&entry.id)
            || !valid_catalog_tool_revision(entry.revision)
            || allowed.insert(entry.id.as_str(), entry.revision).is_some()
        {
            return Err(ConnectionError::InvalidAnkdArgument(
                "tool search inventory requires unique IDs with valid revisions",
            ));
        }
    }
    Ok(allowed)
}

fn valid_tool_evidence(evidence: &AnkdToolEvidence, tenant_id: u64) -> bool {
    let signature = &evidence.signature;
    valid_evidence_key(&evidence.knowledge_key)
        && data::lower_hex(&evidence.receipt_sha256, 64)
        && signature.tenant_id == tenant_id
        && signature.domain_id != 0
        && signature.intent_id == FIND_TOOL_INTENT_ID
        && (signature.subject_id != 0 || signature.object_id != 0)
        && signature.answer_type != 0
        && signature.ontology_version != 0
}

fn valid_tool_citations(citations: &[AnkdToolCitation]) -> bool {
    (1..=2).contains(&citations.len())
        && citations.iter().all(|citation| {
            (1..=TOOL_SEARCH_MAX_QUOTE_BYTES).contains(&citation.quote.len())
                && citation.end <= TOOL_SEARCH_MAX_SOURCE_BYTES
                && citation.end.checked_sub(citation.start) == Some(citation.quote.len() as u32)
        })
        && (citations.len() != 2
            || (citations[0].start, citations[0].end) != (citations[1].start, citations[1].end))
}

fn valid_tool_match_terms(terms: &[String]) -> bool {
    (1..=TOOL_SEARCH_MAX_TERMS).contains(&terms.len())
        && terms.iter().all(|term| {
            !term.is_empty() && term.chars().count() <= 64 && !term.chars().any(char::is_whitespace)
        })
        && terms.windows(2).all(|pair| pair[0] < pair[1])
}

fn tool_search_end(
    body: &[u8],
    tenant_id: u64,
    inventory: &BTreeMap<&str, u64>,
    limit: Option<usize>,
) -> Result<AnkdToolSearchResult, &'static str> {
    let reply: ToolSearchReply = json_object(body)?;
    let ToolSearchCandidates {
        vectorizer,
        candidates,
    } = reply.tool_search;
    let limit = limit
        .filter(|&value| value != 0)
        .unwrap_or(TOOL_SEARCH_DEFAULT_LIMIT);
    if !reply.found
        || vectorizer != TOOL_SEARCH_VECTORIZER
        || candidates.len() > limit
        || reply.snapshot == 0 && !candidates.is_empty()
        || candidates.windows(2).any(|pair| {
            pair[0].score < pair[1].score
                || pair[0].score == pair[1].score && pair[0].id >= pair[1].id
        })
    {
        return Err("invalid ANKD tool search result");
    }

    let mut seen = BTreeSet::new();
    for candidate in &candidates {
        if inventory.get(candidate.id.as_str()) != Some(&candidate.revision)
            || !seen.insert(candidate.id.as_str())
            || !valid_catalog_tool_name(&candidate.name)
            || !valid_tool_evidence(&candidate.evidence, tenant_id)
            || candidate.source.trim().is_empty()
            || candidate.source.len() > MAX_EVIDENCE_SOURCE_BYTES
            || !valid_tool_citations(&candidate.citations)
            || !valid_tool_match_terms(&candidate.matched_terms)
            || !candidate.score.is_finite()
            || candidate.score <= 0.0
            || candidate.score > 1.0
        {
            return Err("invalid ANKD tool search candidate");
        }
    }
    Ok(AnkdToolSearchResult {
        snapshot: reply.snapshot,
        vectorizer,
        candidates,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvidenceProtocol {
    Legacy,
    Status,
    Choices,
    ChoicePreviews,
}

impl EvidenceProtocol {
    fn kind(self) -> &'static str {
        match self {
            Self::Legacy => "ankd_evidence",
            Self::Status => "ankd_evidence_status",
            Self::Choices => "ankd_evidence_choices",
            Self::ChoicePreviews => "ankd_evidence_choice_previews",
        }
    }
}

fn valid_evidence_spans(spans: &[AnkdEvidenceSpan]) -> bool {
    spans
        .windows(2)
        .all(|pair| (pair[0].start, pair[0].end) < (pair[1].start, pair[1].end))
        && spans.iter().all(|span| {
            !span.quote.is_empty()
                && span.end.checked_sub(span.start).map(u64::from) == Some(span.quote.len() as u64)
        })
}

fn valid_choice_preview(choice: &AnkdEvidenceChoice, protocol: EvidenceProtocol) -> bool {
    if protocol != EvidenceProtocol::ChoicePreviews {
        return choice.spans.is_empty() && !choice.spans_truncated;
    }
    choice.spans.len() <= MAX_CHOICE_PREVIEW_SPANS
        && choice
            .spans
            .iter()
            .map(|span| span.quote.len())
            .sum::<usize>()
            <= MAX_CHOICE_PREVIEW_QUOTE_BYTES
        && valid_evidence_spans(&choice.spans)
}

fn evidence_end(
    body: &[u8],
    key: Option<&str>,
    protocol: EvidenceProtocol,
) -> Result<AnkdEvidenceLookup, &'static str> {
    let report: AnkdEvidenceLookup = json_object(body)?;
    if report.found != report.evidence.is_some()
        || report.ambiguous && (report.found || protocol == EvidenceProtocol::Legacy)
        || (!report.choices.is_empty() || report.choices_truncated)
            && (!matches!(
                protocol,
                EvidenceProtocol::Choices | EvidenceProtocol::ChoicePreviews
            ) || !report.ambiguous)
        || report.choices_truncated && report.choices.len() != MAX_EVIDENCE_CHOICES
        || report.choices.len() > MAX_EVIDENCE_CHOICES
        || report
            .choices
            .windows(2)
            .any(|pair| pair[0].key >= pair[1].key)
        || report.choices.iter().any(|choice| {
            !valid_evidence_key(&choice.key)
                || key.is_some_and(|expected| choice.key != expected)
                || choice.source.trim().is_empty()
                || choice.source.len() > MAX_EVIDENCE_SOURCE_BYTES
                || !data::lower_hex(&choice.sha256, 64)
                || !valid_choice_preview(choice, protocol)
        })
        || report.evidence.as_ref().is_some_and(|evidence| {
            !valid_evidence_key(&evidence.key)
                || key.is_some_and(|expected| evidence.key != expected)
                || !data::lower_hex(&evidence.sha256, 64)
                || evidence.spans.is_empty()
                || !valid_evidence_spans(&evidence.spans)
        })
    {
        return Err("invalid ANKD evidence");
    }
    Ok(report)
}

impl Connection {
    /// Probe the optional ANKD v1 operations on this serial JSON connection.
    /// The result is cached for the lifetime of the bridge connection.
    pub async fn supports_ankd(&mut self) -> Result<bool, ConnectionError> {
        if let Some(supported) = self.ankd_support {
            return Ok(supported);
        }
        let supported = self.ankd_capability("ankd_capabilities").await?;
        self.ankd_support = Some(supported);
        Ok(supported)
    }

    /// Probe optional automatic search independently of qualification support.
    pub async fn supports_ankd_search(&mut self) -> Result<bool, ConnectionError> {
        if let Some(supported) = self.ankd_search_support {
            return Ok(supported);
        }
        let supported = self.ankd_capability("ankd_search_capabilities").await?;
        self.ankd_search_support = Some(supported);
        Ok(supported)
    }

    /// Probe optional excerpt lookup independently of full receipt search.
    pub async fn supports_ankd_evidence(&mut self) -> Result<bool, ConnectionError> {
        if let Some(supported) = self.ankd_evidence_support {
            return Ok(supported);
        }
        let supported = self.ankd_capability("ankd_evidence_capabilities").await?;
        self.ankd_evidence_support = Some(supported);
        Ok(supported)
    }

    /// Probe optional evidence lookup with an explicit ambiguity outcome.
    pub async fn supports_ankd_evidence_status(&mut self) -> Result<bool, ConnectionError> {
        if let Some(supported) = self.ankd_evidence_status_support {
            return Ok(supported);
        }
        let supported = self
            .ankd_capability("ankd_evidence_status_capabilities")
            .await?;
        self.ankd_evidence_status_support = Some(supported);
        Ok(supported)
    }

    /// Probe optional evidence lookup with a list of candidate receipts.
    pub async fn supports_ankd_evidence_choices(&mut self) -> Result<bool, ConnectionError> {
        if let Some(supported) = self.ankd_evidence_choices_support {
            return Ok(supported);
        }
        let supported = self
            .ankd_capability("ankd_evidence_choices_capabilities")
            .await?;
        self.ankd_evidence_choices_support = Some(supported);
        Ok(supported)
    }

    /// Probe optional evidence lookup with verified excerpts for candidate receipts.
    pub async fn supports_ankd_evidence_choice_previews(
        &mut self,
    ) -> Result<bool, ConnectionError> {
        if let Some(supported) = self.ankd_evidence_choice_previews_support {
            return Ok(supported);
        }
        let supported = self
            .ankd_capability("ankd_evidence_choice_previews_capabilities")
            .await?;
        self.ankd_evidence_choice_previews_support = Some(supported);
        Ok(supported)
    }

    /// Probe optional ANKD tool discovery on a serial JSON connection.
    /// The result is cached for the lifetime of the bridge connection.
    pub async fn supports_ankd_tool_search(&mut self) -> Result<bool, ConnectionError> {
        if let Some(supported) = self.ankd_tool_search_support {
            return Ok(supported);
        }
        let supported = self
            .ankd_capability("ankd_tool_search_capabilities")
            .await?;
        self.ankd_tool_search_support = Some(supported);
        Ok(supported)
    }

    async fn ankd_capability(&mut self, kind: &'static str) -> Result<bool, ConnectionError> {
        if self.hello.codec != Codec::Json1 {
            return Ok(false);
        }
        match self
            .ankd_exchange(kind, Empty {}, MAX_CAPABILITY_REPLY_BYTES, capabilities_end)
            .await
        {
            Ok(supported) => Ok(supported),
            Err(ConnectionError::Request(ref error))
                if error.code == "INVALID_ARGUMENT"
                    && error.op == "bridge.control"
                    && error.message == "control operation failed" =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Read and verify an exact qualification receipt at a durable snapshot.
    pub async fn ankd_qualification_receipt(
        &mut self,
        tenant_id: u64,
        key: &str,
    ) -> Result<AnkdQualificationReceiptLookup, ConnectionError> {
        if !self.supports_ankd().await? {
            return Err(ConnectionError::AnkdUnavailable);
        }
        self.ankd_exchange(
            "ankd_qualification_receipt",
            LookupRequest {
                tenant_id: tenant_id.to_string(),
                key,
            },
            self.hello.frame_limit,
            |body| receipt_end(body, false),
        )
        .await
    }

    /// Search for a uniquely matched, verified qualification receipt in the
    /// requested tenant at a single durable snapshot.
    pub async fn ankd_search(
        &mut self,
        tenant_id: u64,
        question: &str,
    ) -> Result<AnkdQualificationReceiptLookup, ConnectionError> {
        validate_question(question)?;
        if !self.supports_ankd_search().await? {
            return Err(ConnectionError::AnkdUnavailable);
        }
        self.ankd_exchange(
            "ankd_search",
            SearchRequest {
                tenant_id: tenant_id.to_string(),
                question,
            },
            self.hello.frame_limit,
            |body| receipt_end(body, false),
        )
        .await
    }

    /// Discover up to 64 tool revisions from the caller's authorized catalog.
    /// An empty inventory yields an empty result. Leaving the limit unset
    /// uses the bridge's default of eight candidates.
    ///
    /// Use the exact IDs and revisions from the conversation's tool catalog.
    /// The result can guide function selection and cite ANKD evidence. Check
    /// availability with the tool broker before submitting any tool call.
    pub async fn ankd_tool_search(
        &mut self,
        tenant_id: u64,
        question: &str,
        inventory: &[AnkdCatalogToolRevision],
        limit: Option<usize>,
    ) -> Result<AnkdToolSearchResult, ConnectionError> {
        let allowed = tool_search_inventory(tenant_id, question, inventory, limit)?;
        if !self.supports_ankd_tool_search().await? {
            return Err(ConnectionError::AnkdUnavailable);
        }
        self.ankd_exchange(
            "ankd_tool_search",
            ToolSearchRequest {
                tenant_id: tenant_id.to_string(),
                question,
                inventory,
                limit,
            },
            self.hello.frame_limit,
            |body| tool_search_end(body, tenant_id, &allowed, limit),
        )
        .await
    }

    /// Read matching verified excerpts in one durable snapshot. A supplied
    /// key restricts the search to that exact qualification in the tenant.
    /// Newer bridges can return candidate receipts and preview excerpts for an ambiguous search.
    /// The oldest bridges report ambiguity as a miss.
    pub async fn ankd_evidence(
        &mut self,
        tenant_id: u64,
        question: &str,
        key: Option<&str>,
    ) -> Result<AnkdEvidenceLookup, ConnectionError> {
        validate_question(question)?;
        if key.is_some_and(|key| !valid_evidence_key(key)) {
            return Err(ConnectionError::InvalidAnkdArgument(
                "evidence key must contain between 1 and 256 UTF-8 bytes",
            ));
        }
        let protocol = if self.supports_ankd_evidence_choice_previews().await? {
            EvidenceProtocol::ChoicePreviews
        } else if self.supports_ankd_evidence_choices().await? {
            EvidenceProtocol::Choices
        } else if self.supports_ankd_evidence_status().await? {
            EvidenceProtocol::Status
        } else if self.supports_ankd_evidence().await? {
            EvidenceProtocol::Legacy
        } else {
            return Err(ConnectionError::AnkdUnavailable);
        };
        self.ankd_exchange(
            protocol.kind(),
            EvidenceRequest {
                tenant_id: tenant_id.to_string(),
                question,
                key,
            },
            self.hello.frame_limit,
            |body| evidence_end(body, key, protocol),
        )
        .await
    }

    /// Qualify and publish a source using a local System One worker. If the
    /// reply is lost, look up the receipt by tenant and key before retrying.
    pub async fn ankd_qualify(
        &mut self,
        request: &Value,
        worker: &AnkdQualificationWorker,
    ) -> Result<AnkdQualificationReceiptLookup, ConnectionError> {
        if !request.is_object() {
            return Err(ConnectionError::InvalidAnkdArgument(
                "qualification request must be an object",
            ));
        }
        if !self.supports_ankd().await? {
            return Err(ConnectionError::AnkdUnavailable);
        }
        self.ankd_exchange(
            "ankd_qualify",
            QualifyRequest {
                request,
                endpoint: &worker.endpoint,
                bearer_token: worker.bearer_token.as_deref(),
                model: worker.model.as_deref(),
            },
            self.hello.frame_limit,
            |body| receipt_end(body, true),
        )
        .await
    }

    async fn ankd_exchange<T>(
        &mut self,
        kind: &'static str,
        request: impl Serialize,
        max_reply_bytes: u32,
        end: impl FnOnce(&[u8]) -> Result<T, &'static str>,
    ) -> Result<T, ConnectionError> {
        let limit = self.hello.frame_limit;
        self.control_exchange(
            |_, id| data::encode(id, kind, request, limit).map_err(ConnectionError::DataEncode),
            |codec, id, reply| {
                control::decode_reply_envelope(codec, id, reply, |_, body| end(body))
            },
            ConnectionError::Request,
            max_reply_bytes,
        )
        .await
    }
}
