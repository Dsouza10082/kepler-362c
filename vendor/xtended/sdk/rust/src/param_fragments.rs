//! Prepare bounded uploads of top-level property parameters for either codec.

use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;
use serde::ser::Error;
use sha2::{Digest, Sha256, digest::Output};

use crate::data::{DataParams, Kind, encode, encode_prepared_operation};
use crate::data_params::{Base64, MAX_ENCODED_PROPERTY_BYTES, Parameters, encode_g2};
use crate::g2_request;
use crate::hello::{Codec, ValueLimits};

pub(crate) struct ParamUpload {
    codec: Codec,
    id: String,
    frame_limit: u32,
    chunk_bytes: usize,
    streams: VecDeque<Stream>,
    operation: Option<Vec<u8>>,
}

struct Stream {
    id: String,
    value: Vec<u8>,
    sent: usize,
    seq: u64,
    start_name: Option<String>,
    digest: Output<Sha256>,
}

#[derive(Serialize)]
struct Start<'a> {
    declared_size: String,
    param: &'a str,
    stream_id: &'a str,
}

#[derive(Serialize)]
struct Chunk<'a> {
    bytes: Base64<'a>,
    seq: String,
    stream_id: &'a str,
}

#[derive(Serialize)]
struct End<'a> {
    sha256: String,
    stream_id: &'a str,
}

impl ParamUpload {
    // The additional selector retains the arguments shared with an inline operation.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_for(
        codec: Codec,
        id: &str,
        kind: Kind,
        text: &str,
        params: &DataParams,
        names: &[&str],
        tx: Option<&str>,
        frame_limit: u32,
        limits: &ValueLimits,
    ) -> Result<Self, serde_json::Error> {
        let mut ids = BTreeMap::new();
        for &name in names {
            if !params.contains_key(name) {
                return Err(serde_json::Error::custom("fragmented parameter is missing"));
            }
            if ids.insert(name, 0).is_some() {
                return Err(serde_json::Error::custom(
                    "fragmented parameter was selected more than once",
                ));
            }
        }
        for (index, stream_id) in ids.values_mut().enumerate() {
            *stream_id = u32::try_from(index + 1)
                .map_err(|_| serde_json::Error::custom("too many fragmented parameters"))?;
        }
        let operation = match codec {
            Codec::Json1 => encode_prepared_operation(
                id,
                kind,
                text,
                Parameters::new(params, limits).with_streams(&ids),
                tx,
                frame_limit,
            )?,
            Codec::G2Bin1 => g2_request::operation_with_streams(
                id,
                kind,
                text,
                params,
                &ids,
                tx,
                frame_limit,
                limits,
            )?,
        };
        let chunk_bytes = if ids.is_empty() {
            0
        } else {
            chunk_size(codec, id, frame_limit)?
        };
        let mut streams = VecDeque::new();
        let mut remaining = limits.max_value_bytes.min(MAX_ENCODED_PROPERTY_BYTES);
        for (name, stream_id) in ids {
            let value = encode_g2(&params[name], limits, remaining)?;
            remaining -= value.len() as u64;
            let stream_id = stream_id.to_string();
            let digest = Sha256::digest(&value);
            start_frame(codec, id, name, &stream_id, value.len(), frame_limit)?;
            end_frame(codec, id, &stream_id, &digest, frame_limit)?;
            streams.push_back(Stream {
                id: stream_id,
                value,
                sent: 0,
                seq: 0,
                start_name: Some(name.into()),
                digest,
            });
        }
        Ok(Self {
            codec,
            id: id.into(),
            frame_limit,
            chunk_bytes,
            streams,
            operation: Some(operation),
        })
    }

    /// Return one fragment envelope at a time, followed by the owner operation.
    /// Only allocation can fail here, since `prepare` checks every frame size.
    pub(crate) fn next_frame(&mut self) -> Result<Option<Vec<u8>>, serde_json::Error> {
        let Some(stream) = self.streams.front_mut() else {
            return Ok(self.operation.take());
        };
        if let Some(name) = &stream.start_name {
            let frame = start_frame(
                self.codec,
                &self.id,
                name,
                &stream.id,
                stream.value.len(),
                self.frame_limit,
            )?;
            stream.start_name = None;
            return Ok(Some(frame));
        }
        if stream.sent == stream.value.len() {
            let frame = end_frame(
                self.codec,
                &self.id,
                &stream.id,
                &stream.digest,
                self.frame_limit,
            )?;
            self.streams.pop_front();
            return Ok(Some(frame));
        }

        let end = (stream.sent + self.chunk_bytes).min(stream.value.len());
        let bytes = &stream.value[stream.sent..end];
        let frame = match self.codec {
            Codec::Json1 => json_chunk(&self.id, &stream.id, stream.seq, bytes, self.frame_limit)?,
            Codec::G2Bin1 => {
                g2_request::param_chunk(&self.id, &stream.id, stream.seq, bytes, self.frame_limit)?
            }
        };
        stream.sent = end;
        stream.seq += 1;
        Ok(Some(frame))
    }
}

fn start_frame(
    codec: Codec,
    id: &str,
    name: &str,
    stream_id: &str,
    bytes: usize,
    frame_limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    match codec {
        Codec::Json1 => encode(
            id,
            "value_start",
            Start {
                declared_size: bytes.to_string(),
                param: name,
                stream_id,
            },
            frame_limit,
        ),
        Codec::G2Bin1 => g2_request::param_start(id, name, stream_id, bytes, frame_limit),
    }
}

fn end_frame(
    codec: Codec,
    id: &str,
    stream_id: &str,
    digest: &Output<Sha256>,
    frame_limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    match codec {
        Codec::Json1 => encode(
            id,
            "value_end",
            End {
                sha256: format!("{digest:x}"),
                stream_id,
            },
            frame_limit,
        ),
        Codec::G2Bin1 => g2_request::param_end(
            id,
            stream_id,
            digest[..].try_into().expect("fixed digest width"),
            frame_limit,
        ),
    }
}

fn json_chunk(
    id: &str,
    stream_id: &str,
    seq: u64,
    bytes: &[u8],
    frame_limit: u32,
) -> Result<Vec<u8>, serde_json::Error> {
    encode(
        id,
        "value_chunk",
        Chunk {
            bytes: Base64(bytes),
            seq: seq.to_string(),
            stream_id,
        },
        frame_limit,
    )
}

fn chunk_size(codec: Codec, id: &str, frame_limit: u32) -> Result<usize, serde_json::Error> {
    let bytes = match codec {
        Codec::Json1 => {
            // Base64 uses four characters per three bytes; leave room for the
            // longest possible stream and sequence numbers.
            let empty = json_chunk(id, &u32::MAX.to_string(), u64::MAX, &[], frame_limit)?;
            ((frame_limit as usize - empty.len()) / 4) * 3
        }
        Codec::G2Bin1 => g2_request::param_chunk_size(id, frame_limit)?,
    };
    if bytes == 0 {
        return Err(serde_json::Error::custom(
            "frame cannot hold a parameter fragment",
        ));
    }
    Ok(bytes)
}
