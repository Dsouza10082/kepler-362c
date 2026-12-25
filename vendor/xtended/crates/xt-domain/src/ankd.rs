//! ANKD evidence carried beside the question in a durable admitted message.

use serde::{Deserialize, Serialize};

pub const ANKD_EVIDENCE_MARKER: &str =
    "\n\nANKD evidence from a verified TacDB receipt follows as JSON data.\n";
/// Reserved at admission. Earlier journals could also contain a user-written legacy marker.
pub const CURRENT_ANKD_EVIDENCE_MARKER: &str =
    "\n\nANKD selected evidence for this turn (TacDB receipt data).\n";
/// Reserved at admission when only part of a compound question has evidence.
pub const INCOMPLETE_ANKD_EVIDENCE_MARKER: &str =
    "\n\nANKD has insufficient evidence for this compound question.\n";
/// Reserved at admission when verified evidence has more than one candidate.
pub const AMBIGUOUS_ANKD_EVIDENCE_MARKER: &str =
    "\n\nANKD has ambiguous verified evidence for this question.\n";
/// Server-authored choices associated with an ambiguous admitted question.
pub const ANKD_RECEIPT_CHOICES_MARKER: &str =
    "\n\nANKD choices for this turn (TacDB receipt references).\n";
/// A server-authored comparison answer associated with the admitted question.
pub const ANKD_COMPARISON_RESPONSE_MARKER: &str =
    "\n\nANKD comparison for this turn (verified TacDB receipts).\n";
pub const MAX_ANKD_CONTEXT_BYTES: usize = 64 * 1024;
const COMPARISON_RESPONSE_V1: u8 = 1;
const COMPARISON_RESPONSE_V2: u8 = 2;
const MAX_COMPARISON_V2_BODY_BYTES: usize = 2 * MAX_ANKD_CONTEXT_BYTES;
const MAX_COMPARISON_CITATIONS: usize = 128;

pub fn has_reserved_ankd_marker(text: &str) -> bool {
    text.contains(CURRENT_ANKD_EVIDENCE_MARKER)
        || text.contains(ANKD_EVIDENCE_MARKER)
        || text.contains(INCOMPLETE_ANKD_EVIDENCE_MARKER)
        || text.contains(AMBIGUOUS_ANKD_EVIDENCE_MARKER)
        || text.contains(ANKD_RECEIPT_CHOICES_MARKER)
        || text.contains(ANKD_COMPARISON_RESPONSE_MARKER)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnkdComparisonResponse {
    pub answer: String,
    pub links: Option<AnkdComparisonLinks>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdComparisonLinks {
    pub receipts: [AnkdComparisonReceipt; 2],
    pub citations: Vec<AnkdComparisonCitation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdComparisonReceipt {
    pub tenant_id: u64,
    pub key: String,
    pub source: String,
    pub sha256: String,
    pub snapshot: u64,
}

/// All offsets are UTF-8 bytes. The answer range excludes the trailing LF.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdComparisonCitation {
    pub receipt_index: usize,
    pub answer_start: u64,
    pub answer_end: u64,
    pub quote_start: u64,
    pub source_start: u64,
    pub source_end: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComparisonResponseV1<T> {
    version: u8,
    answer: T,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComparisonResponseV2<T, L> {
    version: u8,
    answer: T,
    links: L,
}

fn valid_comparison_text(text: &str) -> bool {
    !text.trim().is_empty() && !has_reserved_ankd_marker(text)
}

fn encode_comparison(
    question: &str,
    answer: &str,
    response: impl Serialize,
    body_limit: usize,
) -> Option<String> {
    if answer.len() > MAX_ANKD_CONTEXT_BYTES
        || !valid_comparison_text(question)
        || !valid_comparison_text(answer)
    {
        return None;
    }
    let body = serde_json::to_string(&response).ok()?;
    (body.len() <= body_limit).then(|| format!("{question}{ANKD_COMPARISON_RESPONSE_MARKER}{body}"))
}

/// Encode a legacy v1 comparison without citation links.
pub fn encode_comparison_answer(question: &str, answer: &str) -> Option<String> {
    encode_comparison(
        question,
        answer,
        ComparisonResponseV1 {
            version: COMPARISON_RESPONSE_V1,
            answer,
        },
        MAX_ANKD_CONTEXT_BYTES,
    )
}

/// Encode a comparison after the daemon has verified its receipt pair.
pub fn encode_comparison_response(
    question: &str,
    answer: &str,
    links: &AnkdComparisonLinks,
) -> Option<String> {
    if !valid_comparison_links(answer, links) {
        return None;
    }
    encode_comparison(
        question,
        answer,
        ComparisonResponseV2 {
            version: COMPARISON_RESPONSE_V2,
            answer,
            links,
        },
        MAX_COMPARISON_V2_BODY_BYTES,
    )
}

/// Decode the server-authored suffix. Its payload stays out of the visible
/// question even when malformed or from an unknown version.
pub fn split_ankd_comparison_response(text: &str) -> (&str, Option<AnkdComparisonResponse>) {
    let Some((question, body)) = text.split_once(ANKD_COMPARISON_RESPONSE_MARKER) else {
        return (text, None);
    };
    if body.len() > MAX_COMPARISON_V2_BODY_BYTES || !valid_comparison_text(question) {
        return (question, None);
    }
    if let Ok(response) =
        serde_json::from_str::<ComparisonResponseV2<String, AnkdComparisonLinks>>(body)
    {
        let response = (response.version == COMPARISON_RESPONSE_V2
            && response.answer.len() <= MAX_ANKD_CONTEXT_BYTES
            && valid_comparison_text(&response.answer)
            && valid_comparison_links(&response.answer, &response.links))
        .then_some(AnkdComparisonResponse {
            answer: response.answer,
            links: Some(response.links),
        });
        return (question, response);
    }
    if body.len() > MAX_ANKD_CONTEXT_BYTES {
        return (question, None);
    }
    let Ok(response) = serde_json::from_str::<ComparisonResponseV1<String>>(body) else {
        return (question, None);
    };
    let response = (response.version == COMPARISON_RESPONSE_V1
        && valid_comparison_text(&response.answer))
    .then_some(AnkdComparisonResponse {
        answer: response.answer,
        links: None,
    });
    (question, response)
}

/// The runtime and retry paths consume the same validated answer from v1 and v2.
pub fn split_ankd_comparison_answer(text: &str) -> (&str, Option<String>) {
    let (question, response) = split_ankd_comparison_response(text);
    (question, response.map(|response| response.answer))
}

fn valid_comparison_links(answer: &str, links: &AnkdComparisonLinks) -> bool {
    let [left, right] = &links.receipts;
    if !(2..=MAX_COMPARISON_CITATIONS).contains(&links.citations.len())
        || left.tenant_id != right.tenant_id
        || left.key == right.key
        || links.receipts.iter().any(|receipt| {
            receipt.tenant_id == 0
                || receipt.key.trim().is_empty()
                || receipt.key.len() > 256
                || receipt.key.chars().any(char::is_control)
                || receipt.source.trim().is_empty()
                || receipt.source.len() > 2048
                || !valid_ankd_sha256(&receipt.sha256)
                || receipt.snapshot == 0
        })
    {
        return false;
    }
    let mut previous_end = 0;
    let mut present = [false; 2];
    for citation in &links.citations {
        if citation.answer_start < previous_end || !valid_comparison_citation(answer, citation) {
            return false;
        }
        let Some(present) = present.get_mut(citation.receipt_index) else {
            return false;
        };
        *present = true;
        previous_end = citation.answer_end;
    }
    present.into_iter().all(|present| present)
}

fn valid_comparison_citation(answer: &str, citation: &AnkdComparisonCitation) -> bool {
    let (Ok(start), Ok(end), Ok(quote_start)) = (
        usize::try_from(citation.answer_start),
        usize::try_from(citation.answer_end),
        usize::try_from(citation.quote_start),
    ) else {
        return false;
    };
    let Some(quote_end) = citation
        .source_end
        .checked_sub(citation.source_start)
        .and_then(|length| usize::try_from(length).ok())
        .and_then(|length| quote_start.checked_add(length))
    else {
        return false;
    };
    if citation.source_end > u64::from(u32::MAX)
        || start >= quote_start
        || quote_start >= quote_end
        || quote_end >= end
        || (start > 0 && answer.as_bytes().get(start - 1) != Some(&b'\n'))
        || (end < answer.len() && answer.as_bytes().get(end) != Some(&b'\n'))
        || answer.get(quote_start..quote_end).is_none()
        || answer.get(quote_end..end) != Some("»")
    {
        return false;
    }
    let Some(prefix) = answer.get(start..quote_start) else {
        return false;
    };
    let side = match citation.receipt_index {
        0 => "A",
        1 => "B",
        _ => return false,
    };
    ["UTF-8 bytes", "bytes UTF-8"].iter().any(|label| {
        prefix
            == format!(
                "{side} · {label} {}–{} · «",
                citation.source_start, citation.source_end,
            )
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdReceiptChoice {
    pub key: String,
    pub source: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<AnkdSpan>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spans_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdReceiptChoices {
    pub tenant_id: u64,
    pub snapshot: u64,
    pub choices: Vec<AnkdReceiptChoice>,
    pub truncated: bool,
}

pub fn valid_ankd_sha256(sha256: &str) -> bool {
    sha256.len() == 64
        && sha256
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn split_ankd_receipt_choices(text: &str) -> (&str, Option<AnkdReceiptChoices>) {
    if text.contains(ANKD_COMPARISON_RESPONSE_MARKER) {
        return (text, None);
    }
    let Some((question, data)) = text.rsplit_once(ANKD_RECEIPT_CHOICES_MARKER) else {
        return (text, None);
    };
    if data.len() > MAX_ANKD_CONTEXT_BYTES {
        return (text, None);
    }
    let Ok(choices) = serde_json::from_str::<AnkdReceiptChoices>(data) else {
        return (text, None);
    };
    if choices.tenant_id == 0
        || choices.choices.is_empty()
        || choices.choices.len() > 16
        || choices.truncated && choices.choices.len() != 16
        || choices
            .choices
            .windows(2)
            .any(|pair| pair[0].key >= pair[1].key)
        || choices.choices.iter().any(|choice| {
            choice.key.trim().is_empty()
                || choice.key.len() > 256
                || choice.key.chars().any(char::is_control)
                || choice.source.trim().is_empty()
                || choice.source.len() > 2048
                || !valid_ankd_sha256(&choice.sha256)
                || !valid_choice_preview(&choice.spans)
        })
    {
        return (text, None);
    }
    (question, Some(choices))
}

fn valid_choice_preview(spans: &[AnkdSpan]) -> bool {
    spans.len() <= 8
        && spans.iter().map(|span| span.quote.len()).sum::<usize>() <= 2048
        && spans.iter().all(valid_span)
        && spans
            .windows(2)
            .all(|pair| (pair[0].start, pair[0].end) < (pair[1].start, pair[1].end))
}

fn valid_span(span: &AnkdSpan) -> bool {
    !span.quote.is_empty() && span.end.checked_sub(span.start) == Some(span.quote.len() as u64)
}

/// Same compound syntax as the TacDB projection, scoped to direct questions.
pub fn split_ankd_compound_question(question: &str) -> Option<[&str; 2]> {
    fn language(question: &str) -> Option<&'static str> {
        match question
            .split_whitespace()
            .next()?
            .to_ascii_lowercase()
            .as_str()
        {
            "what" | "which" | "who" | "where" => Some("en"),
            "qual" | "quais" | "quem" | "onde" => Some("pt"),
            _ => None,
        }
    }

    let question = question.trim();
    let body = question.strip_suffix('?').unwrap_or(question);
    let (first, second) = body.split_once('?')?;
    let first_language = language(first)?;
    (!second.contains('?') && language(second) == Some(first_language))
        .then(|| [first.trim(), second.trim()])
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdReceiptContext {
    pub tenant_id: u64,
    pub key: String,
    #[serde(rename = "receipt_sha256")]
    pub sha256: String,
    pub snapshot: Option<u64>,
    pub spans: Vec<AnkdSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnkdSpan {
    pub start: u64,
    pub end: u64,
    pub quote: String,
}

pub struct AdmittedAnkdEvidence {
    /// False for the historical shape, which is only presentation metadata.
    pub current_format: bool,
    pub context: AnkdReceiptContext,
}

/// Split a recorded suffix after validating its shape. Callers must reserve
/// the current marker on input before relying on it as server-provided data.
pub fn split_ankd_evidence(text: &str) -> (&str, Option<AdmittedAnkdEvidence>) {
    if let Some((question, _)) = text.split_once(ANKD_COMPARISON_RESPONSE_MARKER) {
        return (question, None);
    }
    let (question, choices) = split_ankd_receipt_choices(text);
    if choices.is_some() {
        return (question, None);
    }
    if let Some(question) = text
        .strip_suffix(INCOMPLETE_ANKD_EVIDENCE_MARKER)
        .or_else(|| text.strip_suffix(AMBIGUOUS_ANKD_EVIDENCE_MARKER))
    {
        return (question, None);
    }
    let suffix = [
        (CURRENT_ANKD_EVIDENCE_MARKER, true),
        (ANKD_EVIDENCE_MARKER, false),
    ]
    .into_iter()
    .filter_map(|(marker, current)| {
        text.rsplit_once(marker)
            .map(|(question, data)| (question, data, current))
    })
    .max_by_key(|(question, _, _)| question.len());
    let Some((question, data, current_format)) = suffix else {
        return (text, None);
    };
    if data.len() > MAX_ANKD_CONTEXT_BYTES {
        return (text, None);
    }
    let Ok(context) = serde_json::from_str::<AnkdReceiptContext>(data) else {
        return (text, None);
    };
    if current_format && context.snapshot.is_none()
        || context.tenant_id == 0
        || context.key.trim().is_empty()
        || context.key.len() > 256
        || context.key.chars().any(char::is_control)
        || !valid_ankd_sha256(&context.sha256)
        || context.spans.is_empty()
        || !context.spans.iter().all(valid_span)
    {
        return (text, None);
    }
    (
        question,
        Some(AdmittedAnkdEvidence {
            current_format,
            context,
        }),
    )
}
