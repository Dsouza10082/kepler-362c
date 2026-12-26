//! One asynchronous startup exchange for the provisional serial Go bridge.
//!
//! This is a component over caller-owned streams, not a connection or process
//! owner. Both startup frames are JSON under the pre-hello cap, even when the
//! selected codec is binary. Call once on a fresh transport. An error or dropped
//! exchange can leave partial framing progress: abandon those streams rather
//! than retrying. Timeouts, cancellation and process cleanup belong to the caller.

use std::error::Error;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::framing::{
    DEFAULT_FRAME_LIMIT, FrameError, PRE_HELLO_FRAME_LIMIT, read_frame, validate_frame_limit,
    write_frame,
};

const PROTOCOL: &str = "tacdb-bridge/1";
const DIALECT: &str = "tacdb-cypher/1";

/// Codecs understood by this startup component; no operation codec is provided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    #[serde(rename = "json/1")]
    Json1,
    #[serde(rename = "g2bin/1")]
    G2Bin1,
}

/// A borrowed offer. The current Go profile echoes `frame_limit` exactly and
/// selects binary whenever offered, independently of the codec array order.
#[derive(Debug, Clone, Copy)]
pub struct HelloOffer<'a> {
    pub client_version: &'a str,
    pub codecs: &'a [Codec],
    pub frame_limit: u32,
}

impl Default for HelloOffer<'static> {
    fn default() -> Self {
        Self {
            client_version: concat!("tacdb-rust/", env!("CARGO_PKG_VERSION")),
            codecs: &[Codec::G2Bin1, Codec::Json1],
            frame_limit: DEFAULT_FRAME_LIMIT,
        }
    }
}

/// Durability labels of the current Go startup profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Durability {
    #[serde(rename = "group_sync")]
    GroupSync,
    #[serde(rename = "sync")]
    Sync,
    #[serde(rename = "async")]
    Async,
}

/// Signed-64-bit-compatible limits reported by the Go value codec.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValueLimits {
    pub max_depth: u64,
    pub max_value_bytes: u64,
    /// Maximum collection elements. Zero permits scalars and empty collections.
    pub max_value_elements: u64,
    pub max_map_key_bytes: u64,
    pub max_vector_dimensions: u64,
}

/// Validated startup metadata. Accepting it does not create a negotiated
/// transport, authenticate the executable or establish complete SDK support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedHello {
    pub codec: Codec,
    pub frame_limit: u32,
    pub bridge_version: String,
    pub engine_version: String,
    pub durability: Durability,
    pub create: bool,
    pub read_only: bool,
    pub busy_timeout_ns: u64,
    pub max_active_transactions: u64,
    pub max_write_tx_duration_ns: u64,
    pub value_limits: ValueLimits,
    pub result_memory_bytes: u64,
    pub query_memory_bytes: u64,
    pub query_work_units: u64,
}

/// Common startup codes, with an opaque forward-compatible case.
/// See [StartupRejection::typed_code] for the full code inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupCode {
    Locked,
    Corrupt,
    UnsafePath,
    RecoveryRequired,
    UnsupportedFormat,
    InvalidArgument,
    VersionIncompatible,
    Io,
    NoSpace,
    ResourceLimit,
    Canceled,
    Deadline,
    ReadOnly,
    Closed,
    Unknown(String),
}

/// A well-formed negative startup result; it is distinct from transport failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupRejection {
    pub code: StartupCode,
    pub message: String,
}

impl StartupRejection {
    /// Interpret the bridge code using the full SDK inventory.
    pub fn typed_code(&self) -> crate::Code {
        use crate::Code;

        match &self.code {
            StartupCode::Locked => Code::Locked,
            StartupCode::Corrupt => Code::Corrupt,
            StartupCode::UnsafePath => Code::UnsafePath,
            StartupCode::RecoveryRequired => Code::RecoveryRequired,
            StartupCode::UnsupportedFormat => Code::UnsupportedFormat,
            StartupCode::InvalidArgument => Code::InvalidArgument,
            StartupCode::VersionIncompatible => Code::VersionIncompatible,
            StartupCode::Io => Code::Io,
            StartupCode::NoSpace => Code::NoSpace,
            StartupCode::ResourceLimit => Code::ResourceLimit,
            StartupCode::Canceled => Code::Canceled,
            StartupCode::Deadline => Code::Deadline,
            StartupCode::ReadOnly => Code::ReadOnly,
            StartupCode::Closed => Code::Closed,
            StartupCode::Unknown(code) => Code::from(code.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloOutcome {
    Accepted(AcceptedHello),
    Rejected(StartupRejection),
}

/// Local offer/encoding failures, framing failures, and invalid peer replies.
#[derive(Debug)]
pub enum HelloError {
    InvalidOffer(&'static str),
    Encoding(serde_json::Error),
    Frame(FrameError),
    MissingResponse,
    InvalidResponse(&'static str),
}

impl fmt::Display for HelloError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOffer(reason) => write!(out, "invalid startup offer: {reason}"),
            Self::Encoding(_) => out.write_str("could not encode the startup hello"),
            Self::Frame(error) => write!(out, "startup framing failed: {error}"),
            Self::MissingResponse => out.write_str("EOF before a startup response"),
            Self::InvalidResponse(reason) => write!(out, "invalid startup response: {reason}"),
        }
    }
}
impl Error for HelloError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Encoding(error) => Some(error),
            Self::Frame(error) => Some(error),
            _ => None,
        }
    }
}
impl From<FrameError> for HelloError {
    fn from(error: FrameError) -> Self {
        Self::Frame(error)
    }
}

// Field order defines the single compact, sorted-key request representation.
#[derive(Serialize)]
struct WireOffer<'a> {
    client_version: &'a str,
    codecs: &'a [Codec],
    frame_limit: u32,
    protocol: &'static str,
    #[serde(rename = "type")]
    kind: &'static str,
}

/// Send one hello, flush it once, and read exactly one startup response.
///
/// No stream is shut down, no following frame is consumed and no failed
/// exchange is retried. Local validation/encoding completes before any I/O.
pub async fn exchange_hello<R, W>(
    reader: &mut R,
    writer: &mut W,
    offer: &HelloOffer<'_>,
) -> Result<HelloOutcome, HelloError>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    validate_frame_limit(offer.frame_limit)
        .map_err(|_| HelloError::InvalidOffer("frame limit is outside the startup profile"))?;
    if offer.client_version.is_empty()
        || offer.client_version.len() > PRE_HELLO_FRAME_LIMIT as usize
        || offer.codecs.is_empty()
        || offer.codecs.len() > 2
        || offer.codecs.len() == 2 && offer.codecs[0] == offer.codecs[1]
    {
        return Err(HelloError::InvalidOffer(
            "invalid client version or codec offer",
        ));
    }
    // The raw version is bounded first, so even escaping an invalid oversized
    // local offer has bounded cost. write_frame rejects encoded excess before I/O.
    let bytes = serde_json::to_vec(&WireOffer {
        client_version: offer.client_version,
        codecs: offer.codecs,
        frame_limit: offer.frame_limit,
        protocol: PROTOCOL,
        kind: "hello",
    })
    .map_err(HelloError::Encoding)?;
    write_frame(writer, &bytes, PRE_HELLO_FRAME_LIMIT).await?;
    drop(bytes);
    writer.flush().await.map_err(FrameError::from)?;
    let reply = read_frame(reader, PRE_HELLO_FRAME_LIMIT)
        .await?
        .ok_or(HelloError::MissingResponse)?;
    parse_reply(&reply, offer)
}

// Missing and explicitly null fields must differ: Option<T> by itself accepts
// null as absence and could hide fields from the wrong startup variant.
struct Field<T>(Option<T>);
impl<T> Default for Field<T> {
    fn default() -> Self {
        Self(None)
    }
}
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Field<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::deserialize(d).map(|value| Self(Some(value)))
    }
}
impl<T> Field<T> {
    fn required(self) -> Result<T, HelloError> {
        self.0
            .ok_or(HelloError::InvalidResponse("missing startup field"))
    }
    fn present(&self) -> bool {
        self.0.is_some()
    }
}

// A strict union of known fields avoids a permissive JSON Value map (which
// would erase duplicate keys). Cross-variant fields are rejected below.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WireReply {
    #[serde(rename = "type")]
    kind: Field<String>,
    protocol: Field<String>,
    codec: Field<Codec>,
    frame_limit: Field<u32>,
    bridge_version: Field<String>,
    engine_version: Field<String>,
    dialect: Field<String>,
    durability: Field<Durability>,
    create: Field<bool>,
    read_only: Field<bool>,
    busy_timeout_ns: Field<u64>,
    max_active_transactions: Field<u64>,
    max_write_tx_duration_ns: Field<u64>,
    value_limits: Field<ValueLimits>,
    result_memory_bytes: Field<u64>,
    query_memory_bytes: Field<u64>,
    query_work_units: Field<u64>,
    request_id: Field<String>,
    code: Field<String>,
    message: Field<String>,
}

fn positive_i64(number: u64) -> bool {
    number != 0 && i64::try_from(number).is_ok()
}

fn parse_reply(bytes: &[u8], offer: &HelloOffer<'_>) -> Result<HelloOutcome, HelloError> {
    let wire: WireReply = serde_json::from_slice(bytes).map_err(|_| {
        HelloError::InvalidResponse("malformed, duplicate or unknown startup field")
    })?;
    if wire.protocol.required()? != PROTOCOL {
        return Err(HelloError::InvalidResponse("unsupported startup protocol"));
    }
    match wire.kind.required()?.as_str() {
        "hello_ok" => {
            if wire.request_id.present() || wire.code.present() || wire.message.present() {
                return Err(HelloError::InvalidResponse(
                    "rejection fields in a successful hello",
                ));
            }
            let codec = wire.codec.required()?;
            let frame_limit = wire.frame_limit.required()?;
            let bridge_version = wire.bridge_version.required()?;
            let engine_version = wire.engine_version.required()?;
            if !offer.codecs.contains(&codec)
                || frame_limit != offer.frame_limit
                || validate_frame_limit(frame_limit).is_err()
                || bridge_version.is_empty()
                || engine_version.is_empty()
                || wire.dialect.required()? != DIALECT
            {
                return Err(HelloError::InvalidResponse(
                    "incompatible startup selection",
                ));
            }
            let accepted = AcceptedHello {
                codec,
                frame_limit,
                bridge_version,
                engine_version,
                durability: wire.durability.required()?,
                create: wire.create.required()?,
                read_only: wire.read_only.required()?,
                busy_timeout_ns: wire.busy_timeout_ns.required()?,
                max_active_transactions: wire.max_active_transactions.required()?,
                max_write_tx_duration_ns: wire.max_write_tx_duration_ns.required()?,
                value_limits: wire.value_limits.required()?,
                result_memory_bytes: wire.result_memory_bytes.required()?,
                query_memory_bytes: wire.query_memory_bytes.required()?,
                query_work_units: wire.query_work_units.required()?,
            };
            let limits = &accepted.value_limits;
            if accepted.create && accepted.read_only
                || i64::try_from(accepted.busy_timeout_ns).is_err()
                || !positive_i64(accepted.max_active_transactions)
                || !positive_i64(accepted.max_write_tx_duration_ns)
                || !positive_i64(accepted.result_memory_bytes)
                || !positive_i64(accepted.query_memory_bytes)
                || accepted.query_work_units == 0
                || i64::try_from(limits.max_value_elements).is_err()
                || ![
                    limits.max_depth,
                    limits.max_value_bytes,
                    limits.max_map_key_bytes,
                    limits.max_vector_dimensions,
                ]
                .into_iter()
                .all(positive_i64)
            {
                return Err(HelloError::InvalidResponse(
                    "invalid effective startup limits",
                ));
            }
            Ok(HelloOutcome::Accepted(accepted))
        }
        "error" => {
            if wire.codec.present()
                || wire.frame_limit.present()
                || wire.bridge_version.present()
                || wire.engine_version.present()
                || wire.dialect.present()
                || wire.durability.present()
                || wire.create.present()
                || wire.read_only.present()
                || wire.busy_timeout_ns.present()
                || wire.max_active_transactions.present()
                || wire.max_write_tx_duration_ns.present()
                || wire.value_limits.present()
                || wire.result_memory_bytes.present()
                || wire.query_memory_bytes.present()
                || wire.query_work_units.present()
                || !wire.request_id.required()?.is_empty()
            {
                return Err(HelloError::InvalidResponse(
                    "non-startup fields in a rejection",
                ));
            }
            let code = parse_code(wire.code.required()?)?;
            let message = wire.message.required()?;
            if message.is_empty() {
                return Err(HelloError::InvalidResponse(
                    "empty startup rejection message",
                ));
            }
            Ok(HelloOutcome::Rejected(StartupRejection { code, message }))
        }
        _ => Err(HelloError::InvalidResponse("unknown startup outcome")),
    }
}

fn parse_code(code: String) -> Result<StartupCode, HelloError> {
    let bytes = code.as_bytes();
    if bytes.is_empty()
        || bytes.len() > PRE_HELLO_FRAME_LIMIT as usize
        || !bytes[0].is_ascii_uppercase()
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
    {
        return Err(HelloError::InvalidResponse(
            "invalid startup rejection code",
        ));
    }
    Ok(match code.as_str() {
        "LOCKED" => StartupCode::Locked,
        "CORRUPT" => StartupCode::Corrupt,
        "UNSAFE_PATH" => StartupCode::UnsafePath,
        "RECOVERY_REQUIRED" => StartupCode::RecoveryRequired,
        "UNSUPPORTED_FORMAT" => StartupCode::UnsupportedFormat,
        "INVALID_ARGUMENT" => StartupCode::InvalidArgument,
        "VERSION_INCOMPATIBLE" => StartupCode::VersionIncompatible,
        "IO" => StartupCode::Io,
        "NO_SPACE" => StartupCode::NoSpace,
        "RESOURCE_LIMIT" => StartupCode::ResourceLimit,
        "CANCELED" => StartupCode::Canceled,
        "DEADLINE" => StartupCode::Deadline,
        "READ_ONLY" => StartupCode::ReadOnly,
        "CLOSED" => StartupCode::Closed,
        _ => StartupCode::Unknown(code),
    })
}
