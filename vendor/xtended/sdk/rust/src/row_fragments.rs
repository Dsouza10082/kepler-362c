//! Bounded verification of serial row fragments in both codecs.

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::ConnectionError;
use crate::data::{decimal, invalid, lower_hex, object};
use crate::data_value::append_base64;
use crate::g2_data::{counter, expect_map, field, string};
use crate::g2_rows::Reader;

#[derive(Debug)]
pub(crate) struct RowFragments {
    limit: u64,
    last_id: u32,
    active: Option<Fragment>,
}

#[derive(Debug)]
struct Fragment {
    id: u32,
    size: usize,
    next_seq: u64,
    bytes: Vec<u8>,
    // The digest is consumed once the full row has been verified.
    digest: Option<Sha256>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start<'a> {
    #[serde(deserialize_with = "decimal")]
    declared_size: u64,
    kind: &'a str,
    request_id: &'a str,
    #[serde(deserialize_with = "decimal")]
    row: u64,
    #[serde(deserialize_with = "decimal")]
    stream_id: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Chunk<'a> {
    bytes: &'a str,
    #[serde(deserialize_with = "decimal")]
    seq: u64,
    #[serde(deserialize_with = "decimal")]
    stream_id: u32,
}

enum ChunkBytes<'a> {
    Base64(&'a str),
    Raw(&'a [u8]),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct End<'a> {
    sha256: &'a str,
    #[serde(deserialize_with = "decimal")]
    stream_id: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker<'a> {
    t: &'a str,
    #[serde(deserialize_with = "decimal")]
    id: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkerRow<'a> {
    #[serde(borrow)]
    rows: [Marker<'a>; 1],
}

impl RowFragments {
    pub(crate) fn new(result_memory_bytes: u64) -> Self {
        Self {
            limit: result_memory_bytes
                .min(u32::MAX as u64)
                .min(isize::MAX as u64),
            last_id: 0,
            active: None,
        }
    }

    pub(crate) fn pending(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn discard(&mut self) {
        self.active = None;
    }

    pub(crate) fn accept(
        &mut self,
        kind: &str,
        payload: &[u8],
        expected_id: &str,
        row: u64,
    ) -> Result<(), ConnectionError> {
        match kind {
            "value_start" => self.start(object(payload)?, expected_id, row),
            "value_chunk" => {
                let chunk: Chunk<'_> = object(payload)?;
                self.chunk(chunk.stream_id, chunk.seq, ChunkBytes::Base64(chunk.bytes))
            }
            "value_end" => {
                let end: End<'_> = object(payload)?;
                self.end(end.stream_id, &sha256_hex(end.sha256)?)
            }
            _ => unreachable!("caller dispatches fragment frames"),
        }
    }

    pub(crate) fn accept_g2(
        &mut self,
        kind: &str,
        payload: &[u8],
        expected_id: &str,
        row: u64,
    ) -> Result<(), ConnectionError> {
        let mut input = Reader::new(payload);
        match kind {
            "value_start" => {
                expect_map(&mut input, 5)?;
                let start = Start {
                    declared_size: field(&mut input, "declared_size", counter)?,
                    kind: field(&mut input, "kind", string)?,
                    request_id: field(&mut input, "request_id", string)?,
                    row: field(&mut input, "row", counter)?,
                    stream_id: field(&mut input, "stream_id", g2_stream_id)?,
                };
                input.end()?;
                self.start(start, expected_id, row)
            }
            "value_chunk" => {
                expect_map(&mut input, 3)?;
                let bytes = field(&mut input, "bytes", g2_bytes)?;
                let seq = field(&mut input, "seq", counter)?;
                let stream_id = field(&mut input, "stream_id", g2_stream_id)?;
                input.end()?;
                self.chunk(stream_id, seq, ChunkBytes::Raw(bytes))
            }
            "value_end" => {
                expect_map(&mut input, 2)?;
                let digest = field(&mut input, "sha256", g2_bytes)?
                    .try_into()
                    .map_err(|_| invalid("invalid row fragment digest width"))?;
                let stream_id = field(&mut input, "stream_id", g2_stream_id)?;
                input.end()?;
                self.end(stream_id, digest)
            }
            _ => unreachable!("caller dispatches fragment frames"),
        }
    }

    fn start(
        &mut self,
        start: Start<'_>,
        expected_id: &str,
        row: u64,
    ) -> Result<(), ConnectionError> {
        if self.pending()
            || start.kind != "row"
            || start.request_id != expected_id
            || start.row != row
            || start.stream_id <= self.last_id
            || start.declared_size == 0
        {
            return Err(invalid("invalid row fragment declaration"));
        }
        if start.declared_size > self.limit {
            return Err(ConnectionError::DataResultLimit);
        }
        let size =
            usize::try_from(start.declared_size).map_err(|_| ConnectionError::DataResultLimit)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| ConnectionError::DataResultLimit)?;
        self.active = Some(Fragment {
            id: start.stream_id,
            size,
            next_seq: 0,
            bytes,
            digest: Some(Sha256::new()),
        });
        self.last_id = start.stream_id;
        Ok(())
    }

    fn receiving(&mut self, id: u32) -> Result<&mut Fragment, ConnectionError> {
        self.active
            .as_mut()
            .filter(|fragment| fragment.id == id && fragment.digest.is_some())
            .ok_or_else(|| invalid("no matching active row fragment"))
    }

    fn chunk(&mut self, id: u32, seq: u64, chunk: ChunkBytes<'_>) -> Result<(), ConnectionError> {
        let fragment = self.receiving(id)?;
        if seq != fragment.next_seq {
            return Err(invalid("invalid row fragment sequence"));
        }
        let old_len = fragment.bytes.len();
        let remaining = fragment.size - old_len;
        match chunk {
            ChunkBytes::Base64(text) if !text.is_empty() => {
                append_base64(text, &mut fragment.bytes, remaining)
                    .map_err(|_| invalid("invalid or oversized row fragment bytes"))?;
            }
            ChunkBytes::Raw(bytes) if !bytes.is_empty() && bytes.len() <= remaining => {
                fragment.bytes.extend_from_slice(bytes);
            }
            _ => return Err(invalid("empty or oversized row fragment bytes")),
        }
        fragment
            .digest
            .as_mut()
            .expect("receiving requires a digest")
            .update(&fragment.bytes[old_len..]);
        // Every successfully decoded chunk makes progress within the u32 byte cap.
        fragment.next_seq += 1;
        Ok(())
    }

    fn end(&mut self, id: u32, expected: &[u8; 32]) -> Result<(), ConnectionError> {
        let fragment = self.receiving(id)?;
        if fragment.bytes.len() != fragment.size {
            return Err(invalid("invalid row fragment length"));
        }
        let digest = fragment
            .digest
            .as_ref()
            .expect("receiving requires a digest");
        if digest.clone().finalize()[..] != expected[..] {
            return Err(invalid("row fragment digest does not match"));
        }
        fragment.digest = None;
        Ok(())
    }

    pub(crate) fn take_row(&mut self, payload: &[u8]) -> Result<Vec<u8>, ConnectionError> {
        let MarkerRow { rows: [marker] } = object(payload)?;
        if marker.t != "stream" {
            return Err(invalid("invalid fragmented row marker type"));
        }
        self.take_verified_row(marker.id)
    }

    pub(crate) fn take_g2_row(&mut self, payload: &[u8]) -> Result<Vec<u8>, ConnectionError> {
        let mut input = Reader::new(payload);
        input.tag(1)?; // One value follows the row width.
        input.tag(0x16)?;
        let id = u32::try_from(input.varint()?).map_err(|_| invalid("invalid row fragment ID"))?;
        input.end()?;
        self.take_verified_row(id)
    }

    fn take_verified_row(&mut self, id: u32) -> Result<Vec<u8>, ConnectionError> {
        let fragment = self
            .active
            .as_ref()
            .ok_or_else(|| invalid("row marker before fragment"))?;
        if id != fragment.id || fragment.digest.is_some() {
            return Err(invalid("invalid or premature fragmented row marker"));
        }
        Ok(self.active.take().expect("verified active fragment").bytes)
    }
}

fn g2_stream_id(input: &mut Reader<'_>) -> Result<u32, ConnectionError> {
    u32::try_from(counter(input)?).map_err(|_| invalid("invalid row fragment ID"))
}

fn g2_bytes<'a>(input: &mut Reader<'a>) -> Result<&'a [u8], ConnectionError> {
    input.tag(5)?;
    let size = input.u32()? as usize;
    input.take(size)
}

fn sha256_hex(text: &str) -> Result<[u8; 32], ConnectionError> {
    if !lower_hex(text, 64) {
        return Err(invalid("invalid row fragment digest"));
    }
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).expect("checked hex");
    }
    Ok(bytes)
}
