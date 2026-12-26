//! Full-text match locations for the opt-in serial data profiles.

use std::io;

use serde::{Deserialize, Serialize};

use crate::ConnectionError;
use crate::data::{self, Reply, ResultFrames, ResultPayload};
use crate::g2_data::{counter, expect_map, field, string};
use crate::g2_rows::Reader;
use crate::hello::Codec;
use crate::search::{self, ExpansionPolicy, TextSearchStats, is_default};

pub(crate) const MAX_REPLY_FRAME_BYTES: u32 = 50 << 10;
const MAX_ROW_BYTES: usize = 48 << 10;
const MAX_FIELDS: usize = 16;

/// Options for finding match locations and surrounding text in an index entity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HighlightOptions {
    /// Restrict to these properties. An empty list selects all index fields.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    /// Code points of surrounding text on either side. Zero defaults to 30.
    #[serde(skip_serializing_if = "is_default")]
    pub context: u32,
    /// Maximum fragments per field. Zero defaults to three.
    #[serde(skip_serializing_if = "is_default")]
    pub max_fragments: u32,
    /// Maximum gap, in code points, between matches that can be joined.
    #[serde(skip_serializing_if = "is_default")]
    pub join_distance: u32,
    /// Expand the query's last token by prefix.
    #[serde(skip_serializing_if = "is_default")]
    pub prefix: bool,
    /// Expand terms by edit distance. Mutually exclusive with prefix mode.
    #[serde(skip_serializing_if = "is_default")]
    pub fuzzy: bool,
    /// Edit distance in fuzzy mode, up to two. Zero defaults to one.
    #[serde(skip_serializing_if = "is_default")]
    pub max_distance: u32,
    /// Minimum length in code points for expansion. Zero defaults to three.
    #[serde(skip_serializing_if = "is_default")]
    pub min_term_length: u32,
    /// Maximum expansions per term, up to 1,024. Zero uses the engine default.
    #[serde(skip_serializing_if = "is_default")]
    pub max_expansions: u32,
    /// Policy when more terms match than the expansion limit.
    #[serde(skip_serializing_if = "is_default")]
    pub on_expansion_limit: ExpansionPolicy,
}

/// A half-open byte range in the original UTF-8 text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextSpan {
    #[serde(deserialize_with = "data::decimal")]
    pub start: u64,
    #[serde(deserialize_with = "data::decimal")]
    pub end: u64,
}

/// An excerpt and its half-open byte range in the original UTF-8 text.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextFragment {
    #[serde(deserialize_with = "data::decimal")]
    pub start: u64,
    #[serde(deserialize_with = "data::decimal")]
    pub end: u64,
    pub text: String,
}

/// Match ranges and excerpts for one index field.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldHighlight {
    pub field: String,
    /// All matching ranges, including ones outside the selected fragments.
    #[serde(rename = "spans")]
    pub matches: Vec<TextSpan>,
    pub fragments: Vec<TextFragment>,
}

/// Highlighted fields in index declaration order.
#[derive(Debug, PartialEq, Eq)]
pub struct HighlightResult {
    pub fields: Vec<FieldHighlight>,
    /// Whether matching terms were considered without truncated expansions.
    pub complete: bool,
    pub expansions: u32,
    pub stats: TextSearchStats,
}

#[derive(Serialize)]
struct Highlight<'a> {
    index: &'a str,
    entity: String,
    query: &'a str,
    initial_credit: u32,
    #[serde(flatten)]
    options: &'a HighlightOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    tx: Option<&'a str>,
}

pub(crate) fn entity_id(entity: u64) -> Result<String, serde_json::Error> {
    if entity == 0 {
        return Err(serde_json::Error::io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "entity ID must be nonzero",
        )));
    }
    Ok(entity.to_string())
}

pub(crate) fn encode(
    id: &str,
    index: &str,
    entity: u64,
    query: &str,
    options: &HighlightOptions,
    tx: Option<&str>,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    search::encode_request(
        id,
        "highlight",
        Highlight {
            index,
            entity: entity_id(entity)?,
            query,
            initial_credit: limit,
            options,
            tx,
        },
        limit,
    )
}

#[derive(Default)]
pub(crate) struct HighlightFrames {
    frames: ResultFrames,
    fields: Vec<FieldHighlight>,
}

impl HighlightFrames {
    pub(crate) fn accept(
        &mut self,
        codec: Codec,
        bytes: &[u8],
        expected_id: &str,
    ) -> Result<Reply<HighlightResult>, ConnectionError> {
        let fields = &mut self.fields;
        self.frames.accept_with(
            codec,
            bytes,
            expected_id,
            false,
            |frames, part| match part {
                ResultPayload::Header => {
                    let names = frames
                        .columns()?
                        .iter()
                        .map(|column| (column.name.as_str(), column.declared_type.as_str()));
                    if names.ne([
                        ("field", "String"),
                        ("spans", "List"),
                        ("fragments", "List"),
                    ]) {
                        return Err(data::invalid("invalid highlight header"));
                    }
                    Ok(Reply::Credit)
                }
                ResultPayload::Rows(payload) => {
                    frames.columns()?;
                    if fields.len() == MAX_FIELDS || payload.len() > MAX_ROW_BYTES {
                        return Err(ConnectionError::DataResultLimit);
                    }
                    let field = match codec {
                        Codec::Json1 => decode_field(payload)?,
                        Codec::G2Bin1 => decode_g2_field(payload)?,
                    };
                    if fields.iter().any(|previous| previous.field == field.field) {
                        return Err(data::invalid("duplicate highlight field"));
                    }
                    fields.push(field);
                    Ok(Reply::Credit)
                }
                ResultPayload::End(payload) => {
                    frames.columns()?;
                    let report = match codec {
                        Codec::Json1 => search::decode_report(payload)?,
                        Codec::G2Bin1 => search::decode_g2_report(payload)?,
                    };
                    Ok(Reply::End(HighlightResult {
                        fields: std::mem::take(fields),
                        complete: report.complete,
                        expansions: report.expansions,
                        stats: report.stats,
                    }))
                }
            },
        )
    }
}

fn decode_field(payload: &[u8]) -> Result<FieldHighlight, ConnectionError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Row {
        rows: [FieldHighlight; 1],
    }
    let Row { rows: [field] } = data::object(payload)?;
    validate_field(field)
}

fn decode_g2_field(payload: &[u8]) -> Result<FieldHighlight, ConnectionError> {
    let mut input = Reader::new(payload);
    expect_map(&mut input, 1)?;
    let row = field(&mut input, "rows", |input| {
        input.tag(7)?;
        if input.u32()? != 1 {
            return Err(data::invalid("expected one G2 highlight field"));
        }
        expect_map(input, 3)?;
        // Offset maps contain a map header and two named, nonempty counters.
        const MIN_SPAN_BYTES: usize = 5 + (4 + 3 + 6) + (4 + 5 + 6);
        const MIN_FRAGMENT_BYTES: usize = MIN_SPAN_BYTES + (4 + 4 + 5);
        Ok(FieldHighlight {
            field: field(input, "field", string)?.to_owned(),
            fragments: field(input, "fragments", |input| {
                read_g2_list(input, MIN_FRAGMENT_BYTES, |input| {
                    expect_map(input, 3)?;
                    Ok(TextFragment {
                        end: field(input, "end", counter)?,
                        start: field(input, "start", counter)?,
                        text: field(input, "text", string)?.to_owned(),
                    })
                })
            })?,
            matches: field(input, "spans", |input| {
                read_g2_list(input, MIN_SPAN_BYTES, |input| {
                    expect_map(input, 2)?;
                    Ok(TextSpan {
                        end: field(input, "end", counter)?,
                        start: field(input, "start", counter)?,
                    })
                })
            })?,
        })
    })?;
    input.end()?;
    validate_field(row)
}

fn read_g2_list<T>(
    input: &mut Reader<'_>,
    min_item_bytes: usize,
    mut read: impl FnMut(&mut Reader<'_>) -> Result<T, ConnectionError>,
) -> Result<Vec<T>, ConnectionError> {
    input.tag(7)?;
    let count = input.u32()? as usize;
    if count > input.remaining() / min_item_bytes {
        return Err(data::invalid("impossible G2 highlight list count"));
    }
    let mut items = Vec::new();
    items
        .try_reserve_exact(count)
        .map_err(|_| ConnectionError::DataResultLimit)?;
    for _ in 0..count {
        items.push(read(input)?);
    }
    Ok(items)
}

fn validate_field(field: FieldHighlight) -> Result<FieldHighlight, ConnectionError> {
    if field.field.is_empty() || field.matches.is_empty() || field.fragments.is_empty() {
        return Err(data::invalid("empty highlight field or ranges"));
    }
    if !ordered(field.matches.iter().map(|span| (span.start, span.end)))
        || !ordered(
            field
                .fragments
                .iter()
                .map(|fragment| (fragment.start, fragment.end)),
        )
    {
        return Err(data::invalid("unordered or empty highlight ranges"));
    }

    let mut spans = field.matches.iter().peekable();
    for fragment in &field.fragments {
        if fragment.end - fragment.start != fragment.text.len() as u64 {
            return Err(data::invalid(
                "highlight fragment length differs from its range",
            ));
        }
        while spans.peek().is_some_and(|span| span.end <= fragment.start) {
            spans.next();
        }
        let mut includes_match = false;
        while spans.peek().is_some_and(|span| span.start < fragment.end) {
            let span = spans.next().expect("peeked above");
            let valid = [span.start, span.end].iter().all(|offset| {
                offset
                    .checked_sub(fragment.start)
                    .and_then(|relative| usize::try_from(relative).ok())
                    .is_some_and(|relative| fragment.text.is_char_boundary(relative))
            });
            if !valid {
                return Err(data::invalid(
                    "highlight span cuts a fragment or UTF-8 character",
                ));
            }
            includes_match = true;
        }
        if !includes_match {
            return Err(data::invalid("highlight fragment lacks a matching span"));
        }
    }
    Ok(field)
}

fn ordered(ranges: impl Iterator<Item = (u64, u64)>) -> bool {
    let mut end_before = 0;
    for (start, end) in ranges {
        if start < end_before || start >= end {
            return false;
        }
        end_before = end;
    }
    true
}
