use std::collections::BTreeMap;

use serde::ser::Error as _;

use crate::data::{DataParams, Kind};
use crate::data_params::encode_g2;
use crate::hello::ValueLimits;
use crate::highlight::{self, HighlightOptions};
use crate::maintenance::{CheckLevel, CheckRequest, ExportRequest};
use crate::search::{ExpansionPolicy, MAX_BODY_BYTES, TextSearchOptions};

pub(crate) const PROFILE: &str = "prototype-serial-data-g2bin/1";

pub(crate) fn backup(id: &str, path: &str, limit: u32) -> Result<Vec<u8>, serde_json::Error> {
    let mut body = Buffer::new(limit);
    body.map(1)?;
    body.string_field("path", path)?;
    envelope(id, "backup", &body.bytes, limit)
}

pub(crate) fn check(
    id: &str,
    request: CheckRequest,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut body = Buffer::new(limit);
    body.map(1 + usize::from(request.memory_bytes.is_some()))?;
    body.string_field(
        "level",
        match request.level {
            CheckLevel::Full => "full",
            CheckLevel::Structural => "structural",
        },
    )?;
    if let Some(bytes) = request.memory_bytes {
        body.text("memory_bytes")?;
        body.int(bytes)?;
    }
    envelope(id, "check", &body.bytes, limit)
}

pub(crate) fn export(
    id: &str,
    request: ExportRequest<'_>,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut body = Buffer::new(limit);
    body.map(1 + usize::from(request.max_line_bytes.is_some()))?;
    if let Some(bytes) = request.max_line_bytes {
        body.text("max_line_bytes")?;
        body.int(bytes)?;
    }
    body.string_field("path", request.path)?;
    envelope(id, "export", &body.bytes, limit)
}

pub(crate) fn search(
    id: &str,
    index: &str,
    query: &str,
    options: &TextSearchOptions,
    tx: Option<&str>,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let numbers = [
        ("limit", options.limit),
        ("max_distance", options.max_distance),
        ("max_expansions", options.max_expansions),
        ("min_match", options.min_match),
        ("min_term_length", options.min_term_length),
    ];
    let has_fields = !options.fields.is_empty();
    let truncates = options.on_expansion_limit == ExpansionPolicy::TopByDf;
    let count = 3
        + [
            has_fields,
            options.fuzzy,
            truncates,
            options.prefix,
            tx.is_some(),
        ]
        .into_iter()
        .filter(|&present| present)
        .count()
        + numbers.iter().filter(|(_, amount)| *amount != 0).count();
    let mut body = Buffer::new(limit.min(MAX_BODY_BYTES as u32));
    body.map(count)?;
    body.text_search_fields(&options.fields, options.fuzzy, index, limit)?;
    for (name, amount) in numbers {
        body.nonzero_uint_field(name, amount)?;
    }
    body.text_search_query(truncates, options.prefix, query, tx)?;
    envelope(id, "search", &body.bytes, limit)
}

pub(crate) fn highlight(
    id: &str,
    index: &str,
    entity: u64,
    query: &str,
    options: &HighlightOptions,
    tx: Option<&str>,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let entity = highlight::entity_id(entity)?;
    let numbers = [
        ("join_distance", options.join_distance),
        ("max_distance", options.max_distance),
        ("max_expansions", options.max_expansions),
        ("max_fragments", options.max_fragments),
        ("min_term_length", options.min_term_length),
    ];
    let truncates = options.on_expansion_limit == ExpansionPolicy::TopByDf;
    let count = 4
        + [
            options.context != 0,
            !options.fields.is_empty(),
            options.fuzzy,
            truncates,
            options.prefix,
            tx.is_some(),
        ]
        .into_iter()
        .filter(|&present| present)
        .count()
        + numbers.iter().filter(|(_, amount)| *amount != 0).count();
    let mut body = Buffer::new(limit.min(MAX_BODY_BYTES as u32));
    body.map(count)?;
    body.nonzero_uint_field("context", options.context)?;
    body.string_field("entity", &entity)?;
    body.text_search_fields(&options.fields, options.fuzzy, index, limit)?;
    for (name, amount) in numbers {
        body.nonzero_uint_field(name, amount)?;
    }
    body.text_search_query(truncates, options.prefix, query, tx)?;
    envelope(id, "highlight", &body.bytes, limit)
}

pub(crate) fn operation(
    id: &str,
    kind: Kind,
    text: &str,
    params: &DataParams,
    tx: Option<&str>,
    limit: u32,
    limits: &ValueLimits,
) -> Result<Vec<u8>, serde_json::Error> {
    operation_with_streams(id, kind, text, params, &BTreeMap::new(), tx, limit, limits)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn operation_with_streams(
    id: &str,
    kind: Kind,
    text: &str,
    params: &DataParams,
    streams: &BTreeMap<&str, u32>,
    tx: Option<&str>,
    limit: u32,
    limits: &ValueLimits,
) -> Result<Vec<u8>, serde_json::Error> {
    let row_fragments = kind == Kind::QueryWithFragments;
    let kind = kind.name();
    let mut body = Buffer::new(limit);
    body.map(3 + usize::from(tx.is_some()) + usize::from(row_fragments))?;
    body.text("initial_credit")?;
    body.int(i64::from(limit))?;
    body.text("params")?;
    body.map(params.len())?;
    for (name, value) in params {
        body.text(name)?;
        if let Some(&stream_id) = streams.get(name.as_str()) {
            if stream_id == 0 {
                return Err(serde_json::Error::custom(
                    "parameter stream ID must be positive",
                ));
            }
            body.put(&[0x16])?;
            body.varint(u64::from(stream_id))?;
        } else {
            let property = encode_g2(value, limits, body.remaining() as u64)?;
            body.put(&property)?;
        }
    }
    if row_fragments {
        body.text("row_fragments")?;
        body.put(&[1, 1])?; // G2 Bool(true).
    }
    body.text("text")?;
    body.string(text)?;
    if let Some(tx) = tx {
        body.text("tx")?;
        body.string(tx)?;
    }
    envelope(id, kind, &body.bytes, limit)
}

pub(crate) fn param_start(
    id: &str,
    name: &str,
    stream_id: &str,
    bytes: usize,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut body = Buffer::new(limit);
    body.map(3)?;
    body.string_field("declared_size", &bytes.to_string())?;
    body.string_field("param", name)?;
    body.string_field("stream_id", stream_id)?;
    envelope(id, "value_start", &body.bytes, limit)
}

pub(crate) fn param_end(
    id: &str,
    stream_id: &str,
    digest: &[u8; 32],
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut body = Buffer::new(limit);
    body.map(2)?;
    body.bytes_header("sha256", digest.len())?;
    body.put(digest)?;
    body.string_field("stream_id", stream_id)?;
    envelope(id, "value_end", &body.bytes, limit)
}

pub(crate) fn param_chunk(
    id: &str,
    stream_id: &str,
    seq: u64,
    bytes: &[u8],
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let (prefix, suffix) = chunk_metadata(stream_id, seq, bytes.len(), limit)?;
    // Append the fragment directly into its outbound frame.
    envelope_parts(
        id,
        "value_chunk",
        &[&prefix.bytes, bytes, &suffix.bytes],
        limit,
    )
}

pub(crate) fn param_chunk_size(id: &str, limit: u32) -> Result<usize, serde_json::Error> {
    let (prefix, suffix) = chunk_metadata(&u32::MAX.to_string(), u64::MAX, 0, limit)?;
    let empty = envelope_parts(id, "value_chunk", &[&prefix.bytes, &suffix.bytes], limit)?;
    let payload = prefix.bytes.len() + suffix.bytes.len();
    let available = limit as usize - empty.len();
    let mut chunk = available;
    // The envelope's payload-length varint may grow when the chunk is added.
    while chunk + varint_len(payload + chunk) - varint_len(payload) > available {
        chunk -= 1;
    }
    Ok(chunk)
}

fn varint_len(value: usize) -> usize {
    (usize::BITS - value.leading_zeros()).div_ceil(7).max(1) as usize
}

fn chunk_metadata(
    stream_id: &str,
    seq: u64,
    bytes: usize,
    limit: u32,
) -> Result<(Buffer, Buffer), serde_json::Error> {
    let mut prefix = Buffer::new(limit);
    prefix.map(3)?;
    prefix.bytes_header("bytes", bytes)?;
    let mut suffix = Buffer::new(limit);
    suffix.string_field("seq", &seq.to_string())?;
    suffix.string_field("stream_id", stream_id)?;
    Ok((prefix, suffix))
}

pub(crate) fn string_control(
    id: &str,
    kind: &str,
    key: &str,
    value: &str,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut body = Buffer::new(limit);
    body.map(1)?;
    body.text(key)?;
    body.string(value)?;
    envelope(id, kind, &body.bytes, limit)
}

pub(crate) fn credit(
    id: u64,
    target: u64,
    amount: usize,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let amount = i64::try_from(amount).map_err(serde_json::Error::custom)?;
    let mut body = Buffer::new(limit);
    body.map(2)?;
    body.text("bytes")?;
    body.int(amount)?;
    body.text("target")?;
    body.string(&target.to_string())?;
    envelope(&id.to_string(), "credit", &body.bytes, limit)
}

fn envelope(id: &str, kind: &str, body: &[u8], limit: u32) -> Result<Vec<u8>, serde_json::Error> {
    envelope_parts(id, kind, &[body], limit)
}

fn envelope_parts(
    id: &str,
    kind: &str,
    body: &[&[u8]],
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let payload_len = body.iter().map(|part| part.len()).sum();
    let frame_len = 1 + [id.len(), kind.len(), payload_len]
        .into_iter()
        .map(|len| 1 + varint_len(len) + len)
        .sum::<usize>();
    if frame_len > limit as usize {
        return Err(serde_json::Error::custom(
            "G2 request exceeds the negotiated frame limit",
        ));
    }
    let mut frame = Buffer::new(limit);
    frame
        .bytes
        .try_reserve_exact(frame_len)
        .map_err(serde_json::Error::custom)?;
    frame.put(&[1])?;
    frame.field(1, id.as_bytes())?;
    frame.field(2, kind.as_bytes())?;
    frame.field_header(3, payload_len)?;
    for part in body {
        frame.put(part)?;
    }
    Ok(frame.bytes)
}

struct Buffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl Buffer {
    fn new(limit: u32) -> Self {
        Self {
            bytes: Vec::new(),
            limit: limit as usize,
        }
    }

    fn remaining(&self) -> usize {
        self.limit - self.bytes.len()
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), serde_json::Error> {
        if bytes.len() > self.remaining() {
            return Err(serde_json::Error::custom(
                "G2 request exceeds the negotiated frame limit",
            ));
        }
        self.bytes
            .try_reserve(bytes.len())
            .map_err(serde_json::Error::custom)?;
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn count(&mut self, n: usize) -> Result<(), serde_json::Error> {
        self.put(
            &u32::try_from(n)
                .map_err(serde_json::Error::custom)?
                .to_le_bytes(),
        )
    }

    fn map(&mut self, count: usize) -> Result<(), serde_json::Error> {
        self.put(&[8])?;
        self.count(count)
    }

    fn text(&mut self, text: &str) -> Result<(), serde_json::Error> {
        self.count(text.len())?;
        self.put(text.as_bytes())
    }

    fn string(&mut self, text: &str) -> Result<(), serde_json::Error> {
        self.put(&[4])?;
        self.text(text)
    }

    fn string_field(&mut self, key: &str, text: &str) -> Result<(), serde_json::Error> {
        self.text(key)?;
        self.string(text)
    }

    fn text_search_fields(
        &mut self,
        fields: &[String],
        fuzzy: bool,
        index: &str,
        credit: u32,
    ) -> Result<(), serde_json::Error> {
        if !fields.is_empty() {
            self.text("fields")?;
            self.put(&[7])?;
            self.count(fields.len())?;
            for field in fields {
                self.string(field)?;
            }
        }
        if fuzzy {
            self.text("fuzzy")?;
            self.put(&[1, 1])?;
        }
        self.string_field("index", index)?;
        self.text("initial_credit")?;
        self.int(i64::from(credit))
    }

    fn text_search_query(
        &mut self,
        truncates: bool,
        prefix: bool,
        query: &str,
        tx: Option<&str>,
    ) -> Result<(), serde_json::Error> {
        if truncates {
            self.string_field("on_expansion_limit", "top_by_df")?;
        }
        if prefix {
            self.text("prefix")?;
            self.put(&[1, 1])?;
        }
        self.string_field("query", query)?;
        if let Some(tx) = tx {
            self.string_field("tx", tx)?;
        }
        Ok(())
    }

    fn nonzero_uint_field(&mut self, key: &str, value: u32) -> Result<(), serde_json::Error> {
        if value != 0 {
            self.text(key)?;
            self.int(i64::from(value))?;
        }
        Ok(())
    }

    fn bytes_header(&mut self, key: &str, len: usize) -> Result<(), serde_json::Error> {
        self.text(key)?;
        self.put(&[5])?;
        self.count(len)
    }

    fn int(&mut self, n: i64) -> Result<(), serde_json::Error> {
        self.put(&[2])?;
        self.put(&n.to_le_bytes())
    }

    fn field(&mut self, tag: u8, bytes: &[u8]) -> Result<(), serde_json::Error> {
        self.field_header(tag, bytes.len())?;
        self.put(bytes)
    }

    fn field_header(&mut self, tag: u8, len: usize) -> Result<(), serde_json::Error> {
        self.put(&[tag])?;
        self.varint(len as u64)
    }

    fn varint(&mut self, mut number: u64) -> Result<(), serde_json::Error> {
        while number >= 128 {
            self.put(&[((number & 127) as u8) | 128])?;
            number >>= 7;
        }
        self.put(&[number as u8])
    }
}
