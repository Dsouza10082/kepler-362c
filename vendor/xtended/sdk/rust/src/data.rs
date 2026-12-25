//! Inline values and serial data exchange for the opt-in JSON pilot.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::str::FromStr;

use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::ser::Formatter;
use serde_json::value::RawValue;

use crate::ConnectionError;
use crate::control::{
    CommitToken, Envelope as ReplyEnvelope, JsonReply, PROTOCOL, RequestError, bin_envelope,
    bin_error, check_error, details, json_object,
};
use crate::data_params::Parameters;
use crate::data_value::DataValue;
use crate::g2_data;
use crate::g2_rows;
use crate::hello::{Codec, ValueLimits};
use crate::row_fragments::RowFragments;

pub(crate) const PROFILE: &str = "prototype-serial-data-json/1";
pub(crate) const MAX_ROWS: usize = 1024;
pub(crate) const MAX_RESULT_BYTES: usize = 1 << 20;

/// Bound parameters by name. Values may contain any supported inline property
/// value, including nested lists and maps.
pub type DataParams = BTreeMap<String, DataValue>;

/// Column metadata from the result header. The declared type can be "Any".
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataColumn {
    pub name: String,
    #[serde(rename = "type")]
    pub declared_type: String,
}

/// Counters and snapshot reported by the database engine.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataStats {
    #[serde(deserialize_with = "decimal")]
    pub rows: u64,
    #[serde(deserialize_with = "decimal")]
    pub examined: u64,
    #[serde(deserialize_with = "decimal")]
    pub snapshot: u64,
    pub durable: bool,
    pub complete: bool,
    pub plan_mode: String,
    pub plan_cache: String,
    pub replan_reason: String,
    #[serde(deserialize_with = "decimal")]
    pub work_units: u64,
    #[serde(deserialize_with = "decimal")]
    pub nodes_created: u64,
    #[serde(deserialize_with = "decimal")]
    pub nodes_deleted: u64,
    #[serde(deserialize_with = "decimal")]
    pub edges_created: u64,
    #[serde(deserialize_with = "decimal")]
    pub edges_deleted: u64,
    #[serde(deserialize_with = "decimal")]
    pub properties_set: u64,
    #[serde(deserialize_with = "decimal")]
    pub labels_added: u64,
    #[serde(deserialize_with = "decimal")]
    pub labels_removed: u64,
}

/// An acknowledged commit of an exec call.
#[derive(Debug, PartialEq, Eq)]
pub struct DataReceipt {
    pub commit_id: u64,
    pub durable: bool,
    pub token: Option<CommitToken>,
}

/// A fully received inline result.
#[derive(Debug)]
pub struct DataResult {
    pub columns: Vec<DataColumn>,
    pub rows: Vec<Vec<DataValue>>,
    pub stats: DataStats,
    pub receipt: Option<DataReceipt>,
}

/// A completed operation error and any rows collected by a materializing operation.
#[derive(Debug)]
pub struct DataRequestError {
    pub failure: RequestError,
    pub columns: Option<Vec<DataColumn>>,
    pub rows: Vec<Vec<DataValue>>,
    pub stats: Option<DataStats>,
    pub commit_id: Option<u64>,
    pub durable: Option<bool>,
    pub token: Option<CommitToken>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Query,
    QueryWithFragments,
    QueryParallel,
    Exec,
    ExecParallel,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Query | Self::QueryWithFragments => "query",
            Self::QueryParallel => "query_parallel",
            Self::Exec => "exec",
            Self::ExecParallel => "exec_parallel",
        }
    }
}

#[derive(Serialize)]
struct Operation<'a> {
    initial_credit: u32,
    params: Parameters<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    row_fragments: Option<bool>,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    tx: Option<&'a str>,
}

impl Serialize for DataValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut value = serializer
            .serialize_struct("Scalar", if matches!(self, Self::Null) { 1 } else { 2 })?;
        match self {
            Self::Null => value.serialize_field("t", "null")?,
            Self::Bool(item) => {
                value.serialize_field("t", "bool")?;
                value.serialize_field("v", item)?;
            }
            Self::Int(item) => {
                value.serialize_field("t", "int")?;
                value.serialize_field("v", &item.to_string())?;
            }
            Self::Float(item) => {
                value.serialize_field("bits", &format!("{:016x}", item.to_bits()))?;
                value.serialize_field("t", "float")?;
            }
            Self::String(item) => {
                value.serialize_field("t", "string")?;
                value.serialize_field("v", item)?;
            }
            _ => {
                return Err(serde::ser::Error::custom(
                    "the generic DataValue Serde representation supports scalars",
                ));
            }
        }
        value.end()
    }
}

#[derive(Serialize)]
struct Envelope<'a, T> {
    protocol: &'static str,
    request_id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    payload: T,
}

pub(crate) fn encode_operation(
    id: &str,
    kind: Kind,
    text: &str,
    params: &DataParams,
    tx: Option<&str>,
    limit: u32,
    value_limits: &ValueLimits,
) -> Result<Vec<u8>, serde_json::Error> {
    encode_prepared_operation(
        id,
        kind,
        text,
        Parameters::new(params, value_limits),
        tx,
        limit,
    )
}

pub(crate) fn encode_prepared_operation(
    id: &str,
    kind: Kind,
    text: &str,
    params: Parameters<'_>,
    tx: Option<&str>,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    encode(
        id,
        kind.name(),
        Operation {
            initial_credit: limit,
            params,
            row_fragments: (kind == Kind::QueryWithFragments).then_some(true),
            text,
            tx,
        },
        limit,
    )
}

pub(crate) fn encode_credit(id: u64, target: u64, bytes: usize) -> Vec<u8> {
    format!(
        r#"{{"protocol":"{PROTOCOL}","request_id":"{id}","type":"credit","payload":{{"bytes":{bytes},"target":"{target}"}}}}"#
    )
    .into_bytes()
}

pub(crate) fn encode_cancel(id: u64, target: &str) -> Vec<u8> {
    format!(
        r#"{{"protocol":"{PROTOCOL}","request_id":"{id}","type":"cancel","payload":{{"target":"{target}"}}}}"#
    )
    .into_bytes()
}

pub(crate) fn encode(
    id: &str,
    kind: &'static str,
    payload: impl Serialize,
    limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut frame = FrameBuffer {
        bytes: Vec::new(),
        limit: limit as usize,
    };
    Envelope {
        protocol: PROTOCOL,
        request_id: id,
        kind,
        payload,
    }
    .serialize(&mut serde_json::Serializer::with_formatter(
        &mut frame, LtxStrings,
    ))?;
    Ok(frame.bytes)
}

struct FrameBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for FrameBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge));
        }
        self.bytes
            .try_reserve(bytes.len())
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct LtxStrings;

impl Formatter for LtxStrings {
    fn write_string_fragment<W: Write + ?Sized>(
        &mut self,
        writer: &mut W,
        text: &str,
    ) -> io::Result<()> {
        // The standard JSON escapes already match the profile. LTX1 also
        // requires ASCII escapes for these two Unicode separators.
        let mut start = 0;
        for (i, separator) in text.match_indices(['\u{2028}', '\u{2029}']) {
            writer.write_all(&text.as_bytes()[start..i])?;
            writer.write_all(if separator == "\u{2028}" {
                b"\\u2028"
            } else {
                b"\\u2029"
            })?;
            start = i + separator.len();
        }
        writer.write_all(&text.as_bytes()[start..])
    }
}

pub(crate) fn decimal<'de, D: Deserializer<'de>, T: FromStr + ToString>(
    de: D,
) -> Result<T, D::Error> {
    parse_decimal(<&str>::deserialize(de)?)
        .ok_or_else(|| serde::de::Error::custom("invalid decimal"))
}

pub(crate) fn parse_decimal<T: FromStr + ToString>(text: &str) -> Option<T> {
    let value = text.parse::<T>().ok()?;
    (value.to_string() == text).then_some(value)
}

#[derive(Deserialize)]
#[serde(transparent)]
pub(crate) struct Decimal(#[serde(deserialize_with = "decimal")] pub(crate) u64);

#[derive(Deserialize)]
#[serde(transparent)]
pub(crate) struct Token(#[serde(deserialize_with = "token")] pub(crate) CommitToken);

pub(crate) fn lower_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn token<'de, D: Deserializer<'de>>(de: D) -> Result<CommitToken, D::Error> {
    let text = <&str>::deserialize(de)?;
    if !lower_hex(text, 32) {
        return Err(serde::de::Error::custom("invalid commit token"));
    }
    let mut bytes = [0; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).expect("checked hex");
    }
    Ok(CommitToken::from_bytes(bytes))
}

pub(crate) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct End {
    pub(crate) stats: DataStats,
    pub(crate) approximate: bool,
    #[serde(default, deserialize_with = "present")]
    pub(crate) commit_id: Option<Decimal>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) durable: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) token: Option<Token>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Failure {
    pub(crate) code: String,
    pub(crate) message: String,
    pub(crate) op: String,
    pub(crate) retryable: bool,
    #[serde(deserialize_with = "details")]
    pub(crate) details: BTreeMap<String, i64>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) stats: Option<DataStats>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) commit_id: Option<Decimal>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) durable: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) token: Option<Token>,
}

pub(crate) enum Reply<T> {
    Credit,
    End(T),
    Error(Box<DataRequestError>),
    Fatal(RequestError),
}

pub(crate) enum ResultPayload<'a> {
    Header,
    Rows(&'a [u8]),
    End(&'a [u8]),
}

#[derive(Default)]
pub(crate) struct ResultFrames {
    columns: Option<Vec<DataColumn>>,
    rows: Vec<Vec<DataValue>>,
    bytes: usize,
    drain_overflow: bool,
    discarded_rows: u64,
}

impl ResultFrames {
    pub(crate) fn for_shared_exec() -> Self {
        Self {
            drain_overflow: true,
            ..Self::default()
        }
    }

    pub(crate) fn exceeded_limit(&self) -> bool {
        self.bytes > MAX_RESULT_BYTES || self.discarded_rows != 0
    }

    pub(crate) fn accept<T>(
        &mut self,
        bytes: &[u8],
        expected_id: &str,
        allows_receipt: bool,
        decode_end: impl FnOnce(&mut Self, &[u8]) -> Result<T, ConnectionError>,
    ) -> Result<Reply<T>, ConnectionError> {
        self.accept_values(
            Codec::Json1,
            data_envelope(Codec::Json1, bytes, expected_id)?,
            bytes.len(),
            allows_receipt,
            decode_end,
        )
    }

    pub(crate) fn accept_with<T>(
        &mut self,
        codec: Codec,
        bytes: &[u8],
        expected_id: &str,
        allows_receipt: bool,
        decode: impl FnOnce(&mut Self, ResultPayload<'_>) -> Result<Reply<T>, ConnectionError>,
    ) -> Result<Reply<T>, ConnectionError> {
        let envelope = data_envelope(codec, bytes, expected_id)?;
        self.accept_envelope(codec, envelope, bytes.len(), allows_receipt, decode)
    }

    pub(crate) fn accept_g2(
        &mut self,
        bytes: &[u8],
        expected_id: &str,
        allows_receipt: bool,
    ) -> Result<Reply<DataResult>, ConnectionError> {
        self.accept_g2_with_end(bytes, expected_id, allows_receipt, |frames, payload| {
            frames.complete(g2_data::decode_end(payload)?, allows_receipt)
        })
    }

    pub(crate) fn accept_g2_with_end<T>(
        &mut self,
        bytes: &[u8],
        expected_id: &str,
        allows_receipt: bool,
        decode_end: impl FnOnce(&mut Self, &[u8]) -> Result<T, ConnectionError>,
    ) -> Result<Reply<T>, ConnectionError> {
        self.accept_values(
            Codec::G2Bin1,
            data_envelope(Codec::G2Bin1, bytes, expected_id)?,
            bytes.len(),
            allows_receipt,
            decode_end,
        )
    }

    pub(crate) fn accept_result_envelope(
        &mut self,
        codec: Codec,
        envelope: ReplyEnvelope<'_>,
        bytes: usize,
        allows_receipt: bool,
    ) -> Result<Reply<DataResult>, ConnectionError> {
        self.accept_values(
            codec,
            envelope,
            bytes,
            allows_receipt,
            |frames, payload| match codec {
                Codec::Json1 => frames.data_end(payload, allows_receipt),
                Codec::G2Bin1 => frames.complete(g2_data::decode_end(payload)?, allows_receipt),
            },
        )
    }

    fn accept_values<T>(
        &mut self,
        codec: Codec,
        envelope: ReplyEnvelope<'_>,
        bytes: usize,
        allows_receipt: bool,
        decode_end: impl FnOnce(&mut Self, &[u8]) -> Result<T, ConnectionError>,
    ) -> Result<Reply<T>, ConnectionError> {
        self.accept_envelope(
            codec,
            envelope,
            bytes,
            allows_receipt,
            |frames, payload| match payload {
                ResultPayload::Header => Ok(Reply::Credit),
                ResultPayload::Rows(payload) => {
                    let decode = match codec {
                        Codec::Json1 => decode_row,
                        Codec::G2Bin1 => g2_rows::decode_row,
                    };
                    frames.value_row(payload, decode)?;
                    Ok(Reply::Credit)
                }
                ResultPayload::End(payload) => decode_end(frames, payload).map(Reply::End),
            },
        )
    }

    fn accept_envelope<T>(
        &mut self,
        codec: Codec,
        envelope: ReplyEnvelope<'_>,
        bytes: usize,
        allows_receipt: bool,
        decode: impl FnOnce(&mut Self, ResultPayload<'_>) -> Result<Reply<T>, ConnectionError>,
    ) -> Result<Reply<T>, ConnectionError> {
        let payload = envelope.payload;
        match envelope.kind {
            b"header" if self.columns.is_none() => {
                self.account(bytes)?;
                self.columns = Some(decode_columns(codec, payload)?);
                decode(self, ResultPayload::Header)
            }
            b"rows" => {
                self.account(bytes)?;
                decode(self, ResultPayload::Rows(payload))
            }
            b"end" => decode(self, ResultPayload::End(payload)),
            b"error" if envelope.id.is_empty() => decode_fatal(codec, payload).map(Reply::Fatal),
            b"error" => {
                let mut error = decode_data_error(codec, payload, allows_receipt)?;
                error.columns = self.columns.take();
                error.rows = std::mem::take(&mut self.rows);
                Ok(Reply::Error(error))
            }
            _ => Err(invalid("unexpected data response type")),
        }
    }

    pub(crate) fn columns(&self) -> Result<&[DataColumn], ConnectionError> {
        self.columns
            .as_deref()
            .ok_or_else(|| invalid("result payload before header"))
    }

    fn value_row(
        &mut self,
        payload: &[u8],
        decode: impl FnOnce(&[u8], usize) -> Result<Vec<DataValue>, ConnectionError>,
    ) -> Result<(), ConnectionError> {
        let width = self.columns()?.len();
        if self.rows.len() == MAX_ROWS || self.exceeded_limit() {
            if !self.drain_overflow {
                return Err(ConnectionError::DataResultLimit);
            }
            // Validate every row until the terminal receipt, retaining only
            // the bounded prefix the caller could have materialized.
            decode(payload, width)?;
            self.discarded_rows = self
                .discarded_rows
                .checked_add(1)
                .ok_or_else(|| invalid("result row count overflow"))?;
        } else {
            self.rows.push(decode(payload, width)?);
        }
        Ok(())
    }

    fn account(&mut self, bytes: usize) -> Result<(), ConnectionError> {
        let total = self.bytes.saturating_add(bytes);
        if total > MAX_RESULT_BYTES && !self.drain_overflow {
            return Err(ConnectionError::DataResultLimit);
        }
        self.bytes = total;
        Ok(())
    }

    pub(crate) fn data_end(
        &mut self,
        payload: &[u8],
        allows_receipt: bool,
    ) -> Result<DataResult, ConnectionError> {
        self.complete(object(payload)?, allows_receipt)
    }

    fn complete(&mut self, end: End, allows_receipt: bool) -> Result<DataResult, ConnectionError> {
        let rows_seen = (self.rows.len() as u64)
            .checked_add(self.discarded_rows)
            .ok_or_else(|| invalid("result row count overflow"))?;
        let (stats, receipt) = validate_data_end(end, rows_seen, allows_receipt)?;
        let (columns, rows) = self.take_complete_rows()?;
        Ok(DataResult {
            columns,
            rows,
            stats,
            receipt,
        })
    }

    pub(crate) fn take_complete_rows(
        &mut self,
    ) -> Result<(Vec<DataColumn>, Vec<Vec<DataValue>>), ConnectionError> {
        let columns = self
            .columns
            .take()
            .ok_or_else(|| invalid("end before header"))?;
        Ok((columns, std::mem::take(&mut self.rows)))
    }
}

#[derive(Debug)]
pub(crate) enum StreamFrame {
    Header(Vec<DataColumn>),
    Row(Vec<DataValue>),
    Fragment,
    FragmentedRow { payload: Vec<u8>, width: usize },
    End(DataStats),
    Error(Box<DataRequestError>),
    Fatal(RequestError),
}

#[derive(Debug, Default)]
pub(crate) struct StreamFrames {
    width: Option<usize>,
    rows_seen: u64,
    fragments: Option<RowFragments>,
}

impl StreamFrames {
    pub(crate) fn with_fragments(result_memory_bytes: u64) -> Self {
        Self {
            fragments: Some(RowFragments::new(result_memory_bytes)),
            ..Self::default()
        }
    }

    pub(crate) fn accept(
        &mut self,
        bytes: &[u8],
        expected_id: &str,
    ) -> Result<StreamFrame, ConnectionError> {
        self.accept_for(Codec::Json1, bytes, expected_id)
    }

    pub(crate) fn accept_g2(
        &mut self,
        bytes: &[u8],
        expected_id: &str,
    ) -> Result<StreamFrame, ConnectionError> {
        self.accept_for(Codec::G2Bin1, bytes, expected_id)
    }

    fn accept_for(
        &mut self,
        codec: Codec,
        bytes: &[u8],
        expected_id: &str,
    ) -> Result<StreamFrame, ConnectionError> {
        let envelope = data_envelope(codec, bytes, expected_id)?;
        self.accept_envelope(codec, envelope, expected_id)
    }

    pub(crate) fn accept_envelope(
        &mut self,
        codec: Codec,
        envelope: ReplyEnvelope<'_>,
        expected_id: &str,
    ) -> Result<StreamFrame, ConnectionError> {
        let payload = envelope.payload;
        match envelope.kind {
            b"header" if self.width.is_none() => {
                let columns = decode_columns(codec, payload)?;
                self.width = Some(columns.len());
                Ok(StreamFrame::Header(columns))
            }
            b"rows" => {
                let width = self.width.ok_or_else(|| invalid("rows before header"))?;
                let frame = match self
                    .fragments
                    .as_mut()
                    .filter(|fragments| fragments.pending())
                {
                    Some(fragments) => StreamFrame::FragmentedRow {
                        payload: match codec {
                            Codec::Json1 => fragments.take_row(payload)?,
                            Codec::G2Bin1 => fragments.take_g2_row(payload)?,
                        },
                        width,
                    },
                    None => StreamFrame::Row(match codec {
                        Codec::Json1 => decode_row(payload, width)?,
                        Codec::G2Bin1 => g2_rows::decode_row(payload, width)?,
                    }),
                };
                self.rows_seen = self
                    .rows_seen
                    .checked_add(1)
                    .ok_or_else(|| invalid("stream row count overflow"))?;
                Ok(frame)
            }
            b"end" if self.width.is_some() => {
                if self.fragments.as_ref().is_some_and(RowFragments::pending) {
                    return Err(invalid("stream ended with an unfinished row fragment"));
                }
                let end = match codec {
                    Codec::Json1 => object(payload)?,
                    Codec::G2Bin1 => g2_data::decode_end(payload)?,
                };
                let (stats, _) = validate_data_end(end, self.rows_seen, false)?;
                Ok(StreamFrame::End(stats))
            }
            b"value_start" | b"value_chunk" | b"value_end" if self.width.is_some() => {
                let fragments = self
                    .fragments
                    .as_mut()
                    .ok_or_else(|| invalid("row fragments were not requested"))?;
                let kind = std::str::from_utf8(envelope.kind).expect("matched ASCII response tag");
                match codec {
                    Codec::Json1 => fragments.accept(kind, payload, expected_id, self.rows_seen)?,
                    Codec::G2Bin1 => {
                        fragments.accept_g2(kind, payload, expected_id, self.rows_seen)?
                    }
                }
                Ok(StreamFrame::Fragment)
            }
            b"error" => {
                if let Some(fragments) = &mut self.fragments {
                    fragments.discard();
                }
                if envelope.id.is_empty() {
                    decode_fatal(codec, payload).map(StreamFrame::Fatal)
                } else {
                    decode_data_error(codec, payload, false).map(StreamFrame::Error)
                }
            }
            _ => Err(invalid("unexpected data response type")),
        }
    }
}

fn data_envelope<'a>(
    codec: Codec,
    bytes: &'a [u8],
    expected_id: &str,
) -> Result<ReplyEnvelope<'a>, ConnectionError> {
    let envelope = decode_envelope(codec, bytes)?;
    if envelope.id != expected_id.as_bytes()
        && !(envelope.kind == b"error" && envelope.id.is_empty())
    {
        return Err(invalid("response protocol or request ID does not match"));
    }
    Ok(envelope)
}

pub(crate) fn decode_envelope(
    codec: Codec,
    bytes: &[u8],
) -> Result<ReplyEnvelope<'_>, ConnectionError> {
    match codec {
        Codec::Json1 => {
            let envelope: JsonReply<'_> = object(bytes)?;
            if envelope.protocol != PROTOCOL {
                return Err(invalid("response protocol or request ID does not match"));
            }
            Ok(ReplyEnvelope {
                id: envelope.request_id.as_bytes(),
                kind: envelope.kind.as_bytes(),
                payload: envelope.payload.get().as_bytes(),
            })
        }
        Codec::G2Bin1 => bin_envelope(bytes).map_err(invalid),
    }
}

fn decode_columns(codec: Codec, payload: &[u8]) -> Result<Vec<DataColumn>, ConnectionError> {
    if codec == Codec::G2Bin1 {
        return g2_data::decode_columns(payload);
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Header {
        columns: Vec<DataColumn>,
    }
    let header: Header = object(payload)?;
    Ok(header.columns)
}

pub(crate) fn decode_row(payload: &[u8], width: usize) -> Result<Vec<DataValue>, ConnectionError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Row<'a> {
        #[serde(borrow)]
        rows: [Vec<&'a RawValue>; 1],
    }
    let Row { rows: [row] } = object(payload)?;
    if row.len() != width {
        return Err(invalid("row width differs from the header"));
    }
    row.into_iter()
        .map(DataValue::from_wire)
        .collect::<Result<_, _>>()
        .map_err(|_| invalid("invalid or unsupported data JSON"))
}

fn validate_data_end(
    end: End,
    rows_seen: u64,
    allows_receipt: bool,
) -> Result<(DataStats, Option<DataReceipt>), ConnectionError> {
    if end.approximate || end.stats.rows != rows_seen {
        return Err(invalid("invalid estimate flag or result row count"));
    }
    let receipt = match (end.commit_id, end.durable, end.token) {
        (None, None, None) => None,
        (Some(Decimal(commit_id)), Some(durable), token) if allows_receipt => Some(DataReceipt {
            commit_id,
            durable,
            token: token.map(|t| t.0),
        }),
        _ => return Err(invalid("unexpected or incomplete commit receipt")),
    };
    Ok((end.stats, receipt))
}

fn decode_fatal(codec: Codec, payload: &[u8]) -> Result<RequestError, ConnectionError> {
    let failure = match codec {
        Codec::Json1 => object(payload)?,
        Codec::G2Bin1 => bin_error(payload).map_err(invalid)?,
    };
    check_error(&failure).map_err(invalid)?;
    Ok(failure)
}

fn decode_data_error(
    codec: Codec,
    payload: &[u8],
    allows_receipt: bool,
) -> Result<Box<DataRequestError>, ConnectionError> {
    let error = match codec {
        Codec::Json1 => object(payload)?,
        Codec::G2Bin1 => g2_data::decode_error(payload)?,
    };
    let failure = RequestError {
        code: error.code,
        message: error.message,
        op: error.op,
        retryable: error.retryable,
        details: error.details,
    };
    check_error(&failure).map_err(invalid)?;
    if !allows_receipt
        && (error.commit_id.is_some() || error.durable.is_some() || error.token.is_some())
        || (failure.code == "COMMIT_PENDING" && (!allows_receipt || error.token.is_none()))
    {
        return Err(invalid("invalid commit metadata in the data error"));
    }
    Ok(Box::new(DataRequestError {
        failure,
        columns: None,
        rows: Vec::new(),
        stats: error.stats,
        commit_id: error.commit_id.map(|id| id.0),
        durable: error.durable,
        token: error.token.map(|t| t.0),
    }))
}

pub(crate) fn object<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, ConnectionError> {
    json_object(bytes).map_err(|_| invalid("invalid or unsupported data JSON"))
}

pub(crate) fn invalid(description: &'static str) -> ConnectionError {
    ConnectionError::InvalidDataReply(description)
}
