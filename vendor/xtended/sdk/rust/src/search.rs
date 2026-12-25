//! Typed full-text search and shared text operation metadata for the serial profiles.

use std::io;

use serde::{Deserialize, Serialize};
use serde_json::Error;

use crate::ConnectionError;
use crate::control::JsonReply;
use crate::data::{self, ResultFrames};
use crate::data_value::DataValue;
use crate::g2_data::{boolean, counter, expect_map, field, string};
use crate::g2_rows::Reader;

pub(crate) const MAX_BODY_BYTES: usize = 16 << 10;
const MAX_REQUEST_FRAME_BYTES: u32 = MAX_BODY_BYTES as u32 + 128;
pub(crate) const MAX_REPLY_FRAME_BYTES: u32 = 18 << 10;
const MAX_TRUNCATED_TERMS: usize = 1_000;

/// What to do when prefix or fuzzy expansion reaches its term limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpansionPolicy {
    /// Return a resource-limit error.
    #[default]
    Error,
    /// Retain the terms with the highest document frequency.
    TopByDf,
}

/// Options for exact, prefix or fuzzy full-text search.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TextSearchOptions {
    /// Maximum hits, up to 1,024. Zero defaults to ten.
    #[serde(skip_serializing_if = "is_default")]
    pub limit: u32,
    /// Minimum distinct analyzed terms to match. Zero requires all terms.
    ///
    /// A positive value is supported for exact search only.
    #[serde(skip_serializing_if = "is_default")]
    pub min_match: u32,
    /// Restrict to these indexed properties. An empty list searches all fields.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    /// Expand the query's last token by prefix.
    #[serde(skip_serializing_if = "is_default")]
    pub prefix: bool,
    /// Expand query terms by edit distance. Mutually exclusive with prefix mode.
    #[serde(skip_serializing_if = "is_default")]
    pub fuzzy: bool,
    /// Edit distance in fuzzy mode, up to two. Zero defaults to one.
    #[serde(skip_serializing_if = "is_default")]
    pub max_distance: u32,
    /// Minimum length in code points for an expansion. Zero defaults to three.
    #[serde(skip_serializing_if = "is_default")]
    pub min_term_length: u32,
    /// Maximum expansions per term, up to 1,024. Zero selects the engine default.
    #[serde(skip_serializing_if = "is_default")]
    pub max_expansions: u32,
    /// Policy when more terms match than the expansion limit.
    #[serde(skip_serializing_if = "is_default")]
    pub on_expansion_limit: ExpansionPolicy,
}

/// Entity kind indexed by the search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEntityKind {
    Node,
    Edge,
}

/// An entity matching a full-text query.
#[derive(Debug, PartialEq)]
pub struct TextHit {
    pub entity_id: u64,
    pub kind: TextEntityKind,
    pub score: f64,
}

/// Text index work counters and the query terms whose expansion was cut.
#[derive(Debug, PartialEq, Eq)]
pub struct TextSearchStats {
    pub runs: u64,
    pub postings: u64,
    pub tombstones: u64,
    pub df_corrections: u64,
    pub scored: u64,
    pub skipped: u64,
    pub pruned: u64,
    pub runs_pruned: u64,
    pub terms_visited: u64,
    pub headers: u64,
    pub gathered: u64,
    pub truncated_terms: Vec<String>,
    /// Additional truncated terms omitted from the bounded wire report.
    pub truncated_terms_omitted: u32,
}

/// A finished full-text search.
#[derive(Debug, PartialEq)]
pub struct TextSearchResult {
    /// Hits in descending score order, then ascending entity ID.
    pub hits: Vec<TextHit>,
    /// Whether all matching expansions were considered.
    pub complete: bool,
    pub expansions: u32,
    pub stats: TextSearchStats,
}

#[derive(Serialize)]
struct Search<'a> {
    index: &'a str,
    query: &'a str,
    initial_credit: u32,
    #[serde(flatten)]
    options: &'a TextSearchOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    tx: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Counters {
    #[serde(deserialize_with = "data::decimal")]
    runs: u64,
    #[serde(deserialize_with = "data::decimal")]
    postings: u64,
    #[serde(deserialize_with = "data::decimal")]
    tombstones: u64,
    #[serde(deserialize_with = "data::decimal")]
    df_corrections: u64,
    #[serde(deserialize_with = "data::decimal")]
    scored: u64,
    #[serde(deserialize_with = "data::decimal")]
    skipped: u64,
    #[serde(deserialize_with = "data::decimal")]
    pruned: u64,
    #[serde(deserialize_with = "data::decimal")]
    runs_pruned: u64,
    #[serde(deserialize_with = "data::decimal")]
    terms_visited: u64,
    #[serde(deserialize_with = "data::decimal")]
    headers: u64,
    #[serde(deserialize_with = "data::decimal")]
    gathered: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct End {
    complete: bool,
    #[serde(deserialize_with = "data::decimal")]
    expansions: u32,
    stats: Counters,
    truncated_terms: Vec<String>,
    #[serde(deserialize_with = "data::decimal")]
    truncated_terms_omitted: u32,
}

pub(crate) fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

pub(crate) fn encode(
    id: &str,
    index: &str,
    query: &str,
    options: &TextSearchOptions,
    tx: Option<&str>,
    limit: u32,
) -> Result<Vec<u8>, Error> {
    let request = Search {
        index,
        query,
        initial_credit: limit,
        options,
        tx,
    };
    encode_request(id, "search", request, limit)
}

pub(crate) fn encode_request(
    id: &str,
    operation: &'static str,
    request: impl Serialize,
    limit: u32,
) -> Result<Vec<u8>, Error> {
    let frame = data::encode(id, operation, request, limit.min(MAX_REQUEST_FRAME_BYTES))?;
    let envelope: JsonReply<'_> = serde_json::from_slice(&frame)?;
    if envelope.payload.get().len() > MAX_BODY_BYTES {
        return Err(Error::io(io::ErrorKind::FileTooLarge.into()));
    }
    Ok(frame)
}

pub(crate) struct TextReport {
    pub(crate) complete: bool,
    pub(crate) expansions: u32,
    pub(crate) stats: TextSearchStats,
}

pub(crate) fn decode_report(payload: &[u8]) -> Result<TextReport, ConnectionError> {
    if payload.len() > MAX_BODY_BYTES {
        return Err(data::invalid("text operation report exceeds 16 KiB"));
    }
    text_report(data::object(payload)?)
}

pub(crate) fn decode_g2_report(payload: &[u8]) -> Result<TextReport, ConnectionError> {
    if payload.len() > MAX_BODY_BYTES {
        return Err(data::invalid("text operation report exceeds 16 KiB"));
    }
    let mut input = Reader::new(payload);
    expect_map(&mut input, 5)?;
    let end = End {
        complete: field(&mut input, "complete", boolean)?,
        expansions: field(&mut input, "expansions", small_counter)?,
        stats: field(&mut input, "stats", read_counters)?,
        truncated_terms: field(&mut input, "truncated_terms", read_truncated_terms)?,
        truncated_terms_omitted: field(&mut input, "truncated_terms_omitted", small_counter)?,
    };
    input.end()?;
    text_report(end)
}

fn small_counter(input: &mut Reader<'_>) -> Result<u32, ConnectionError> {
    u32::try_from(counter(input)?).map_err(|_| data::invalid("G2 text counter exceeds u32"))
}

fn read_counters(input: &mut Reader<'_>) -> Result<Counters, ConnectionError> {
    expect_map(input, 11)?;
    Ok(Counters {
        df_corrections: field(input, "df_corrections", counter)?,
        gathered: field(input, "gathered", counter)?,
        headers: field(input, "headers", counter)?,
        postings: field(input, "postings", counter)?,
        pruned: field(input, "pruned", counter)?,
        runs: field(input, "runs", counter)?,
        runs_pruned: field(input, "runs_pruned", counter)?,
        scored: field(input, "scored", counter)?,
        skipped: field(input, "skipped", counter)?,
        terms_visited: field(input, "terms_visited", counter)?,
        tombstones: field(input, "tombstones", counter)?,
    })
}

fn read_truncated_terms(input: &mut Reader<'_>) -> Result<Vec<String>, ConnectionError> {
    input.tag(7)?;
    let count = input.u32()? as usize;
    // At least a tag and a four-byte length precede every string.
    if count > MAX_TRUNCATED_TERMS || count > input.remaining() / 5 {
        return Err(data::invalid("invalid G2 truncated term count"));
    }
    (0..count)
        .map(|_| string(input).map(str::to_owned))
        .collect()
}

fn text_report(end: End) -> Result<TextReport, ConnectionError> {
    let truncated = !end.truncated_terms.is_empty() || end.truncated_terms_omitted != 0;
    if end.truncated_terms.len() > MAX_TRUNCATED_TERMS || end.complete == truncated {
        return Err(data::invalid("invalid text operation truncation report"));
    }
    let stats = end.stats;
    Ok(TextReport {
        complete: end.complete,
        expansions: end.expansions,
        stats: TextSearchStats {
            runs: stats.runs,
            postings: stats.postings,
            tombstones: stats.tombstones,
            df_corrections: stats.df_corrections,
            scored: stats.scored,
            skipped: stats.skipped,
            pruned: stats.pruned,
            runs_pruned: stats.runs_pruned,
            terms_visited: stats.terms_visited,
            headers: stats.headers,
            gathered: stats.gathered,
            truncated_terms: end.truncated_terms,
            truncated_terms_omitted: end.truncated_terms_omitted,
        },
    })
}

pub(crate) fn end(
    frames: &mut ResultFrames,
    payload: &[u8],
) -> Result<TextSearchResult, ConnectionError> {
    result_from_report(frames, decode_report(payload)?)
}

pub(crate) fn end_g2(
    frames: &mut ResultFrames,
    payload: &[u8],
) -> Result<TextSearchResult, ConnectionError> {
    result_from_report(frames, decode_g2_report(payload)?)
}

fn result_from_report(
    frames: &mut ResultFrames,
    report: TextReport,
) -> Result<TextSearchResult, ConnectionError> {
    let (columns, rows) = frames.take_complete_rows()?;
    let columns = columns
        .iter()
        .map(|column| (column.name.as_str(), column.declared_type.as_str()));
    if columns.ne([("entity", "String"), ("kind", "String"), ("score", "Float")]) {
        return Err(data::invalid("invalid search header"));
    }
    let hits = rows
        .iter()
        .map(|row| hit(row))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TextSearchResult {
        hits,
        complete: report.complete,
        expansions: report.expansions,
        stats: report.stats,
    })
}

fn hit(row: &[DataValue]) -> Result<TextHit, ConnectionError> {
    let [
        DataValue::String(entity),
        DataValue::String(kind),
        DataValue::Float(score),
    ] = row
    else {
        return Err(data::invalid("invalid search hit types"));
    };
    let entity_id = data::parse_decimal(entity)
        .filter(|&id| id != 0)
        .ok_or_else(|| data::invalid("invalid search entity ID"))?;
    let kind = match kind.as_str() {
        "node" => TextEntityKind::Node,
        "edge" => TextEntityKind::Edge,
        _ => return Err(data::invalid("invalid search entity kind")),
    };
    if !score.is_finite() {
        return Err(data::invalid("invalid search score"));
    }
    Ok(TextHit {
        entity_id,
        kind,
        score: *score,
    })
}
