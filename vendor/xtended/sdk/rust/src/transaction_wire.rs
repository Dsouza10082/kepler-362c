//! Transaction control messages for the serial bridge profiles.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ConnectionError;
use crate::control::{
    CommitToken, Completion, JsonReply, MAX_CONTROL_REPLY_BYTES, PROTOCOL, RequestError,
    bin_envelope, bin_error, check_error, details, json_object,
};
use crate::data::{self, Decimal, Token, invalid, present};
use crate::g2_data::{
    boolean, commit_token, counter, expect_map, field, optional, read_details, read_map, string,
};
use crate::g2_request;
use crate::g2_rows::Reader;
use crate::hello::Codec;

// The Go bridge accepts an opaque operand of up to 64 UTF-8 bytes in a
// 256-byte control payload. The current bridge emits 52 ASCII bytes.
const MAX_TRANSACTION_ID_BYTES: usize = 64;
const MAX_TRANSACTION_PAYLOAD_BYTES: usize = 256;

/// Access and admission policy for a new transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionMode {
    /// Read the latest visible snapshot.
    Read,
    /// Read the latest durable snapshot.
    ReadDurable,
    /// Wait for the writer under the bridge's opening options.
    Write,
    /// Attempt to acquire the writer without waiting.
    TryWrite,
}

impl TransactionMode {
    fn wire_name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReadDurable => "read_durable",
            Self::Write => "write",
            Self::TryWrite => "try_write",
        }
    }
}

/// The receipt returned by a completed explicit commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionReceipt {
    pub commit_id: u64,
    pub durable: bool,
    pub token: CommitToken,
}

/// The bridge's complete transaction error, including known commit metadata.
#[derive(Debug, PartialEq, Eq)]
pub struct TransactionRequestError {
    pub failure: RequestError,
    /// The bridge confirmed its cleanup rollback.
    pub transaction_rolled_back: bool,
    /// A reported commit ID, when the bridge could establish it.
    pub commit_id: Option<u64>,
    /// A known commit token, including an all-zero token when reported.
    pub token: Option<CommitToken>,
}

#[derive(Clone, Copy)]
pub(crate) enum Request<'a> {
    Begin(TransactionMode),
    Commit(&'a str),
    Rollback(&'a str),
}

pub(crate) enum Success {
    Begun(String),
    Committed(TransactionReceipt),
    RolledBack,
}

#[derive(Serialize)]
struct Target<'a> {
    tx: &'a str,
}

pub(crate) fn encode(id: &str, request: Request<'_>) -> Result<Vec<u8>, serde_json::Error> {
    #[derive(Serialize)]
    struct Begin {
        mode: &'static str,
    }

    let limit = MAX_CONTROL_REPLY_BYTES as u32;
    match request {
        Request::Begin(mode) => data::encode(
            id,
            "begin",
            Begin {
                mode: mode.wire_name(),
            },
            limit,
        ),
        Request::Commit(tx) => data::encode(id, "commit", Target { tx }, limit),
        Request::Rollback(tx) => data::encode(id, "rollback", Target { tx }, limit),
    }
}

pub(crate) fn encode_for(
    codec: Codec,
    id: &str,
    request: Request<'_>,
) -> Result<Vec<u8>, serde_json::Error> {
    if codec == Codec::Json1 {
        return encode(id, request);
    }
    let (kind, key, value) = match request {
        Request::Begin(mode) => ("begin", "mode", mode.wire_name()),
        Request::Commit(tx) => ("commit", "tx", tx),
        Request::Rollback(tx) => ("rollback", "tx", tx),
    };
    g2_request::string_control(id, kind, key, value, MAX_CONTROL_REPLY_BYTES as u32)
}

pub(crate) fn decode_reply(
    expected_id: &str,
    bytes: &[u8],
    request: Request<'_>,
) -> Result<Completion<Success, TransactionRequestError>, &'static str> {
    if bytes.len() > MAX_CONTROL_REPLY_BYTES {
        return Err("transaction control frame exceeds the reply bound");
    }
    let reply: JsonReply<'_> = json_object(bytes)?;
    if reply.protocol != PROTOCOL {
        return Err("unexpected transaction control protocol");
    }
    let body = reply.payload.get().as_bytes();
    if reply.request_id.is_empty() && reply.kind == "error" {
        let error = json_object(body)?;
        check_error(&error)?;
        return Ok(Completion::Fatal(error));
    }
    if reply.request_id.is_empty() || reply.request_id != expected_id {
        return Err("transaction response request ID does not match");
    }
    match reply.kind {
        "end" => decode_end(body, request).map(Completion::End),
        "error" => decode_error(body, request).map(Completion::Request),
        _ => Err("unexpected transaction response type"),
    }
}

pub(crate) fn decode_reply_for(
    codec: Codec,
    expected_id: &str,
    bytes: &[u8],
    request: Request<'_>,
) -> Result<Completion<Success, TransactionRequestError>, &'static str> {
    if codec == Codec::Json1 {
        return decode_reply(expected_id, bytes, request);
    }
    if bytes.len() > MAX_CONTROL_REPLY_BYTES {
        return Err("transaction control frame exceeds the reply bound");
    }
    let reply = bin_envelope(bytes)?;
    if reply.id.is_empty() && reply.kind == b"error" {
        let error = bin_error(reply.payload)?;
        check_error(&error)?;
        return Ok(Completion::Fatal(error));
    }
    if reply.id.is_empty() || reply.id != expected_id.as_bytes() {
        return Err("transaction response request ID does not match");
    }
    match reply.kind {
        b"end" => decode_g2_end(reply.payload, request)
            .map(Completion::End)
            .map_err(|_| "invalid G2 transaction conclusion"),
        b"error" => decode_g2_error(reply.payload, request).map(Completion::Request),
        _ => Err("unexpected transaction response type"),
    }
}

fn decode_g2_end(body: &[u8], request: Request<'_>) -> Result<Success, ConnectionError> {
    let mut input = Reader::new(body);
    let result = match request {
        Request::Begin(_) => {
            expect_map(&mut input, 1)?;
            let tx = field(&mut input, "tx", string)?;
            if tx.is_empty()
                || tx.len() > MAX_TRANSACTION_ID_BYTES
                || body.len() > MAX_TRANSACTION_PAYLOAD_BYTES
            {
                return Err(invalid("invalid transaction handle length"));
            }
            Success::Begun(tx.to_owned())
        }
        Request::Commit(_) => {
            expect_map(&mut input, 3)?;
            Success::Committed(TransactionReceipt {
                commit_id: field(&mut input, "commit_id", counter)?,
                durable: field(&mut input, "durable", boolean)?,
                token: field(&mut input, "token", commit_token)?,
            })
        }
        Request::Rollback(_) => {
            expect_map(&mut input, 0)?;
            Success::RolledBack
        }
    };
    input.end()?;
    Ok(result)
}

fn decode_g2_error(
    body: &[u8],
    request: Request<'_>,
) -> Result<TransactionRequestError, &'static str> {
    // Older binary profiles could decline begin before reaching the transaction handler.
    if matches!(request, Request::Begin(_))
        && let Ok(failure) = bin_error(body)
        && failure.code == "INVALID_ARGUMENT"
        && !failure.retryable
    {
        return validate_error(
            TransactionRequestError {
                failure,
                transaction_rolled_back: false,
                commit_id: None,
                token: None,
            },
            request,
        );
    }
    let error = decode_g2_error_fields(body).map_err(|_| "invalid G2 transaction error")?;
    validate_error(error, request)
}

fn decode_g2_error_fields(body: &[u8]) -> Result<TransactionRequestError, ConnectionError> {
    let mut input = Reader::new(body);
    let count = read_map(&mut input)?;
    let code = field(&mut input, "code", string)?.to_owned();
    let commit_id = optional(&mut input, "commit_id", counter)?;
    let details = field(&mut input, "details", read_details)?;
    let message = field(&mut input, "message", string)?.to_owned();
    let op = field(&mut input, "op", string)?.to_owned();
    let retryable = field(&mut input, "retryable", boolean)?;
    let token = optional(&mut input, "token", commit_token)?;
    let transaction_rolled_back = field(&mut input, "transaction_rolled_back", boolean)?;
    if count != 6 + usize::from(commit_id.is_some()) + usize::from(token.is_some()) {
        return Err(invalid("invalid G2 transaction error field count"));
    }
    input.end()?;
    Ok(TransactionRequestError {
        failure: RequestError {
            code,
            message,
            op,
            retryable,
            details,
        },
        transaction_rolled_back,
        commit_id,
        token,
    })
}

fn decode_end(body: &[u8], request: Request<'_>) -> Result<Success, &'static str> {
    match request {
        Request::Begin(_) => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Begin {
                tx: String,
            }

            let Begin { tx } = json_object(body)?;
            if tx.is_empty() || tx.len() > MAX_TRANSACTION_ID_BYTES {
                return Err("invalid transaction handle length");
            }
            // Check the exact encoded operand, including the same string
            // escapes as commit and rollback, before retaining the handle.
            let frame =
                encode("1", Request::Commit(&tx)).map_err(|_| "invalid transaction handle")?;
            let reply: JsonReply<'_> = json_object(&frame)?;
            if reply.payload.get().len() > MAX_TRANSACTION_PAYLOAD_BYTES {
                return Err("transaction handle exceeds the control payload bound");
            }
            Ok(Success::Begun(tx))
        }
        Request::Commit(_) => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Receipt {
                commit_id: Decimal,
                token: Token,
                durable: bool,
            }

            let body: Receipt = json_object(body)?;
            Ok(Success::Committed(TransactionReceipt {
                commit_id: body.commit_id.0,
                durable: body.durable,
                token: body.token.0,
            }))
        }
        Request::Rollback(_) => {
            crate::control::empty_end(Codec::Json1, body)?;
            Ok(Success::RolledBack)
        }
    }
}

fn decode_error(
    body: &[u8],
    request: Request<'_>,
) -> Result<TransactionRequestError, &'static str> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Failure {
        code: String,
        message: String,
        op: String,
        retryable: bool,
        #[serde(deserialize_with = "details")]
        details: BTreeMap<String, i64>,
        transaction_rolled_back: bool,
        #[serde(default, deserialize_with = "present")]
        commit_id: Option<Decimal>,
        #[serde(default, deserialize_with = "present")]
        token: Option<Token>,
    }

    let body: Failure = json_object(body)?;
    let failure = RequestError {
        code: body.code,
        message: body.message,
        op: body.op,
        retryable: body.retryable,
        details: body.details,
    };
    validate_error(
        TransactionRequestError {
            failure,
            transaction_rolled_back: body.transaction_rolled_back,
            commit_id: body.commit_id.map(|id| id.0),
            token: body.token.map(|token| token.0),
        },
        request,
    )
}

fn validate_error(
    error: TransactionRequestError,
    request: Request<'_>,
) -> Result<TransactionRequestError, &'static str> {
    let failure = &error.failure;
    check_error(failure)?;

    let commit_id = error.commit_id;
    let token = error.token;
    let has_receipt = commit_id.is_some() || token.is_some();
    let rolled_back = error.transaction_rolled_back;
    let commit = matches!(request, Request::Commit(_));
    let uncertain_commit = matches!(failure.code.as_str(), "COMMIT_PENDING" | "COMMIT_UNKNOWN");
    let closed_commit = commit
        && matches!(
            failure.code.as_str(),
            "CANCELED"
                | "DEADLINE"
                | "TX_CLOSED"
                | "WRITE_TX_TIMEOUT"
                | "SNAPSHOT_EXPIRED"
                | "CLOSED"
        );
    let nonretryable_rollback =
        matches!(request, Request::Rollback(_)) && failure.code != "TX_IN_USE";
    if (has_receipt || rolled_back) && !commit
        || has_receipt && rolled_back
        || failure.retryable
            && (has_receipt || rolled_back || closed_commit || nonretryable_rollback)
        || commit_id == Some(0)
        || uncertain_commit && (!commit || token.is_none())
    {
        return Err("inconsistent transaction error metadata");
    }
    Ok(error)
}
