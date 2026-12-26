//! Serial control wire subset of the verified provisional Go bridge profile.

use std::collections::BTreeMap;
use std::fmt;
use std::str;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use crate::hello::Codec;

pub(crate) const PROTOCOL: &str = "tacdb-bridge/1";
// The Go control body cap is 4 KiB. Its envelope and our decimal ID
// stay well within the remainder. This bounds synchronous decoding.
pub(crate) const MAX_CONTROL_REPLY_BYTES: usize = 8192;
pub(crate) const MAX_DETAILS: usize = 32;
const EMPTY_MAP: &[u8] = &[8, 0, 0, 0, 0];

/// A complete error response from the provisional bridge.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestError {
    /// Stable code as sent by the bridge, including new codes.
    pub code: String,
    pub message: String,
    pub op: String,
    pub retryable: bool,
    #[serde(deserialize_with = "details")]
    pub details: BTreeMap<String, i64>,
}

impl RequestError {
    /// Interpret the stable code while retaining the bridge value in `code`.
    pub fn typed_code(&self) -> crate::Code {
        crate::Code::from(self.code.as_str())
    }
}

/// The opaque token associated with a sealed commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitToken([u8; 16]);

impl CommitToken {
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Access the opaque token bytes.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// The commit state reported by the current bridge's database handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitState {
    /// The handle never saw the token, or has forgotten it.
    Unknown,
    Pending,
    Volatile,
    Durable,
}

pub(crate) enum Completion<T, E = RequestError> {
    End(T),
    Request(E),
    Fatal(RequestError),
}

pub(crate) enum Request {
    Close,
    Flush,
    ParamFragments,
    CommitStatus(CommitToken),
}

pub(crate) fn encode(codec: Codec, id: &str, request: Request) -> Vec<u8> {
    let kind = match request {
        Request::Close => "close",
        Request::Flush => "flush",
        Request::ParamFragments => "param_fragments",
        Request::CommitStatus(_) => "commit_status",
    };
    match codec {
        Codec::Json1 => {
            let payload = match request {
                Request::Close | Request::Flush | Request::ParamFragments => "{}".to_owned(),
                Request::CommitStatus(token) => {
                    const HEX: &[u8; 16] = b"0123456789abcdef";
                    let mut body = String::from(r#"{"token":""#);
                    for byte in token.0 {
                        body.push(char::from(HEX[(byte >> 4) as usize]));
                        body.push(char::from(HEX[(byte & 15) as usize]));
                    }
                    body.push_str(r#""}"#);
                    body
                }
            };
            format!(
                r#"{{"protocol":"{PROTOCOL}","request_id":"{id}","type":"{kind}","payload":{payload}}}"#,
            )
            .into_bytes()
        }
        Codec::G2Bin1 => {
            let payload = match request {
                Request::Close | Request::Flush | Request::ParamFragments => EMPTY_MAP.to_vec(),
                Request::CommitStatus(token) => [
                    b"\x08\x01\0\0\0\x05\0\0\0token\x05\x10\0\0\0".as_slice(),
                    &token.0,
                ]
                .concat(),
            };
            let mut bytes = vec![1];
            for (tag, field) in [
                (1, id.as_bytes()),
                (2, kind.as_bytes()),
                (3, payload.as_slice()),
            ] {
                // The decimal ID, kind and fixed control body all fit one varint byte.
                bytes.extend([tag, field.len() as u8]);
                bytes.extend(field);
            }
            bytes
        }
    }
}

pub(crate) fn decode_reply<T>(
    codec: Codec,
    expected_id: &str,
    bytes: &[u8],
    end: impl FnOnce(Codec, &[u8]) -> Result<T, &'static str>,
) -> Result<Completion<T>, &'static str> {
    if bytes.len() > MAX_CONTROL_REPLY_BYTES {
        return Err("control frame exceeds the reply bound");
    }
    decode_reply_envelope(codec, expected_id, bytes, end)
}

// Used after the caller has enforced its operation-specific frame bound.
pub(crate) fn decode_reply_envelope<T>(
    codec: Codec,
    expected_id: &str,
    bytes: &[u8],
    end: impl FnOnce(Codec, &[u8]) -> Result<T, &'static str>,
) -> Result<Completion<T>, &'static str> {
    let Envelope { id, kind, payload } = match codec {
        Codec::Json1 => {
            let json: JsonReply<'_> = json_object(bytes)?;
            if json.protocol != PROTOCOL {
                return Err("unexpected control protocol");
            }
            Envelope {
                id: json.request_id.as_bytes(),
                kind: json.kind.as_bytes(),
                payload: json.payload.get().as_bytes(),
            }
        }
        Codec::G2Bin1 => bin_envelope(bytes)?,
    };
    if id != expected_id.as_bytes() && !(id.is_empty() && kind == b"error") {
        return Err("response request ID does not match");
    }
    match kind {
        b"end" => end(codec, payload).map(Completion::End),
        b"error" => {
            let error = match codec {
                Codec::Json1 => json_object(payload)?,
                Codec::G2Bin1 => bin_error(payload)?,
            };
            check_error(&error)?;
            if id.is_empty() {
                Ok(Completion::Fatal(error))
            } else {
                Ok(Completion::Request(error))
            }
        }
        _ => Err("unexpected control response type"),
    }
}

pub(crate) fn empty_end(codec: Codec, payload: &[u8]) -> Result<(), &'static str> {
    match codec {
        Codec::Json1 => {
            let _: Empty = json_object(payload)?;
        }
        Codec::G2Bin1 if payload == EMPTY_MAP => {}
        Codec::G2Bin1 => return Err("expected an empty G2 result map"),
    }
    Ok(())
}

pub(crate) fn status_end(codec: Codec, payload: &[u8]) -> Result<CommitState, &'static str> {
    let state = match codec {
        Codec::Json1 => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct State<'a> {
                state: &'a str,
            }
            let state: State<'_> = json_object(payload)?;
            state.state
        }
        Codec::G2Bin1 => {
            let mut input = Input(payload);
            input.tag(8)?;
            if input.u32()? != 1 {
                return Err("invalid G2 commit status field count");
            }
            input.key("state")?;
            let state = input.string()?;
            input.end()?;
            state
        }
    };
    match state {
        "UNKNOWN" => Ok(CommitState::Unknown),
        "PENDING" => Ok(CommitState::Pending),
        "VOLATILE" => Ok(CommitState::Volatile),
        "DURABLE" => Ok(CommitState::Durable),
        _ => Err("unknown commit status"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JsonReply<'a> {
    pub(crate) protocol: &'a str,
    pub(crate) request_id: &'a str,
    #[serde(rename = "type")]
    pub(crate) kind: &'a str,
    #[serde(borrow)]
    pub(crate) payload: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

pub(crate) fn json_object<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, &'static str> {
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err("control JSON must be an object");
    }
    serde_json::from_slice(bytes).map_err(|_| "invalid control JSON")
}

pub(crate) fn check_error(error: &RequestError) -> Result<(), &'static str> {
    let code = error.code.as_bytes();
    if !code.first().is_some_and(u8::is_ascii_uppercase)
        || !code
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
        || error.message.is_empty()
        || error.op.is_empty()
    {
        return Err("invalid control error fields");
    }
    Ok(())
}

pub(crate) fn details<'de, D: Deserializer<'de>>(de: D) -> Result<BTreeMap<String, i64>, D::Error> {
    struct Details;
    impl<'de> Visitor<'de> for Details {
        type Value = BTreeMap<String, i64>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a bounded object with unique integer detail fields")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut access: M) -> Result<Self::Value, M::Error> {
            let mut map = BTreeMap::new();
            while let Some((key, value)) = access.next_entry::<String, i64>()? {
                if !valid_detail(&key)
                    || map.len() == MAX_DETAILS
                    || map.insert(key, value).is_some()
                {
                    return Err(serde::de::Error::custom("invalid error details"));
                }
            }
            Ok(map)
        }
    }
    de.deserialize_map(Details)
}

pub(crate) fn valid_detail(key: &str) -> bool {
    !key.is_empty() && key.len() <= 64
}

pub(crate) struct Envelope<'a> {
    pub(crate) id: &'a [u8],
    pub(crate) kind: &'a [u8],
    pub(crate) payload: &'a [u8],
}

pub(crate) fn bin_envelope(bytes: &[u8]) -> Result<Envelope<'_>, &'static str> {
    let mut input = Input(bytes);
    input.tag(1)?;
    let id = input.field(1)?;
    let kind = input.field(2)?;
    let payload = input.field(3)?;
    input.end()?;
    Ok(Envelope { id, kind, payload })
}

pub(crate) fn bin_error(bytes: &[u8]) -> Result<RequestError, &'static str> {
    let mut input = Input(bytes);
    input.tag(8)?;
    if input.u32()? != 5 {
        return Err("invalid G2 error field count");
    }
    input.key("code")?;
    let code = input.string()?.to_owned();
    input.key("details")?;
    input.tag(8)?;
    let count = input.u32()? as usize;
    if count > MAX_DETAILS {
        return Err("too many G2 error details");
    }
    let mut details = BTreeMap::new();
    let mut previous = "";
    for _ in 0..count {
        let key = input.text()?;
        if !valid_detail(key) || key <= previous {
            return Err("invalid G2 error detail order");
        }
        previous = key;
        input.tag(2)?;
        let raw = input
            .take(8)?
            .try_into()
            .map_err(|_| "truncated G2 integer")?;
        details.insert(key.to_owned(), i64::from_le_bytes(raw));
    }
    input.key("message")?;
    let message = input.string()?.to_owned();
    input.key("op")?;
    let op = input.string()?.to_owned();
    input.key("retryable")?;
    input.tag(1)?;
    let retryable = match input.byte()? {
        0 => false,
        1 => true,
        _ => return Err("invalid G2 boolean"),
    };
    input.end()?;
    Ok(RequestError {
        code,
        details,
        message,
        op,
        retryable,
    })
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let (head, tail) = self.0.split_at_checked(n).ok_or("truncated G2 field")?;
        self.0 = tail;
        Ok(head)
    }

    fn byte(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }

    fn tag(&mut self, expected: u8) -> Result<(), &'static str> {
        if self.byte()? == expected {
            Ok(())
        } else {
            Err("unexpected G2 tag")
        }
    }

    fn u32(&mut self) -> Result<u32, &'static str> {
        let bytes = self
            .take(4)?
            .try_into()
            .map_err(|_| "truncated G2 counter")?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn text(&mut self) -> Result<&'a str, &'static str> {
        let size = self.u32()? as usize;
        str::from_utf8(self.take(size)?).map_err(|_| "invalid UTF-8 in G2 field")
    }

    fn key(&mut self, expected: &str) -> Result<(), &'static str> {
        if self.text()? == expected {
            Ok(())
        } else {
            Err("unexpected G2 key")
        }
    }

    fn string(&mut self) -> Result<&'a str, &'static str> {
        self.tag(4)?;
        self.text()
    }

    fn field(&mut self, tag: u8) -> Result<&'a [u8], &'static str> {
        self.tag(tag)?;
        let length = self.varint()?;
        let n = usize::try_from(length).map_err(|_| "invalid G2 envelope length")?;
        self.take(n)
    }

    fn varint(&mut self) -> Result<u64, &'static str> {
        let mut value = 0;
        for i in 0..10 {
            let next = self.byte()?;
            if i == 9 && next > 1 || i != 0 && next == 0 {
                return Err("invalid G2 envelope length");
            }
            value |= u64::from(next & 127) << (7 * i);
            if next < 128 {
                return Ok(value);
            }
        }
        Err("invalid G2 envelope length")
    }

    fn end(&self) -> Result<(), &'static str> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err("trailing G2 data")
        }
    }
}
