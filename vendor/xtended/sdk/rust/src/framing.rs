//! Bounded asynchronous frames for `tacdb-bridge/1`.
//!
//! Limits apply to payload bytes, excluding the four-byte length prefix.
//! The caller serializes each direction and keeps the startup limit until
//! negotiation completes. These functions do not flush or close a stream.
//!
//! An error or cancellation may consume or send part of a frame. Abandon
//! that transport rather than retrying a frame on it. A connection should
//! keep a dedicated reader rather than cancel reads with individual queries.

use std::collections::TryReserveError;
use std::error::Error;
use std::fmt;
use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Minimum negotiated payload limit, in bytes.
pub const MIN_FRAME_LIMIT: u32 = 64 << 10;
/// Payload limit before the initial handshake completes.
pub const PRE_HELLO_FRAME_LIMIT: u32 = MIN_FRAME_LIMIT;
/// Default negotiated payload limit, in bytes.
pub const DEFAULT_FRAME_LIMIT: u32 = 256 << 10;
/// Maximum negotiated payload limit, in bytes.
pub const MAX_FRAME_LIMIT: u32 = 1 << 20;

/// A framing, allocation or underlying I/O failure.
#[derive(Debug)]
pub enum FrameError {
    /// The configured limit is outside the protocol range.
    InvalidLimit { limit: u32 },
    /// A zero-length or oversized payload was declared or supplied.
    InvalidLength { length: u64, limit: u32 },
    /// Allocation was refused after a validated payload length.
    Allocation {
        length: usize,
        source: TryReserveError,
    },
    /// An I/O failure, including truncated frames and writers without progress.
    Io(io::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLimit { limit } => write!(
                formatter,
                "frame limit {limit} is outside [{MIN_FRAME_LIMIT}, {MAX_FRAME_LIMIT}]"
            ),
            Self::InvalidLength { length, limit } => {
                write!(formatter, "invalid frame length {length} (limit {limit})")
            }
            Self::Allocation { length, .. } => {
                write!(formatter, "could not reserve {length} frame payload bytes")
            }
            Self::Io(error) => write!(formatter, "frame I/O failed: {error}"),
        }
    }
}

impl Error for FrameError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Allocation { source, .. } => Some(source),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Validate a configured payload limit before reading or writing.
pub fn validate_frame_limit(limit: u32) -> Result<(), FrameError> {
    if !(MIN_FRAME_LIMIT..=MAX_FRAME_LIMIT).contains(&limit) {
        return Err(FrameError::InvalidLimit { limit });
    }
    Ok(())
}

/// Read one frame, returning `None` only for EOF before any prefix byte.
///
/// Partial prefixes and payloads return an I/O error with `UnexpectedEof`.
/// Invalid lengths are rejected before allocating or reading the body.
/// Partial payloads are never returned to the caller.
pub async fn read_frame<R>(reader: &mut R, limit: u32) -> Result<Option<Vec<u8>>, FrameError>
where
    R: AsyncRead + Unpin + ?Sized,
{
    validate_frame_limit(limit)?;
    read_frame_at_most(reader, limit).await
}

// A message-specific limit may be smaller than the negotiated minimum.
pub(crate) async fn read_frame_at_most<R>(
    reader: &mut R,
    limit: u32,
) -> Result<Option<Vec<u8>>, FrameError>
where
    R: AsyncRead + Unpin + ?Sized,
{
    let mut prefix = [0_u8; 4];
    let first = loop {
        match reader.read(&mut prefix).await {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => break result?,
        }
    };
    if first == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut prefix[first..]).await?;
    let length = u32::from_be_bytes(prefix);
    if length == 0 || length > limit {
        return Err(FrameError::InvalidLength {
            length: u64::from(length),
            limit,
        });
    }
    // The protocol cap fits usize on every supported target. Reserve once
    // after validation, then fill exactly that buffer without reading ahead.
    let length = length as usize;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(length)
        .map_err(|source| FrameError::Allocation { length, source })?;
    payload.resize(length, 0);
    reader.read_exact(&mut payload).await?;
    Ok(Some(payload))
}

/// Write a prefix and a borrowed payload without copying the whole frame.
///
/// The limit and payload length are checked before any I/O. Partial writes
/// are completed; a writer returning zero or an impossible count is refused.
pub async fn write_frame<W>(writer: &mut W, payload: &[u8], limit: u32) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    validate_frame_limit(limit)?;
    let length = payload.len() as u64;
    if length == 0 || length > u64::from(limit) {
        return Err(FrameError::InvalidLength { length, limit });
    }
    let prefix = (length as u32).to_be_bytes();
    write_all_borrowed(writer, &prefix).await?;
    write_all_borrowed(writer, payload).await
}

async fn write_all_borrowed<W>(writer: &mut W, mut bytes: &[u8]) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    while !bytes.is_empty() {
        match writer.write(bytes).await {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "frame writer made no progress",
                )
                .into());
            }
            Ok(count) if count <= bytes.len() => bytes = &bytes[count..],
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "frame writer returned an impossible byte count",
                )
                .into());
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
