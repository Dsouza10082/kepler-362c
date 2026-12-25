//! Bounded decoding of binary query rows and their property values.

use std::collections::{BTreeMap, BTreeSet};

use crate::ConnectionError;
use crate::data::invalid;
use crate::data_params::MAX_ENCODED_PROPERTY_BYTES;
use crate::data_value::{
    DataEdge, DataNode, DataPath, DataValue, MAX_DEPTH, MAX_PROPERTY_KEY_BYTES,
    MAX_VECTOR_DIMENSIONS,
};

const QUERY_SCALAR: u8 = 0x10;
const QUERY_NODE: u8 = 0x11;
const QUERY_EDGE: u8 = 0x12;
const QUERY_PATH: u8 = 0x13;
const QUERY_LIST: u8 = 0x14;
const QUERY_MAP: u8 = 0x15;

type DecodeResult<T> = Result<T, ConnectionError>;

pub(crate) fn decode_row(payload: &[u8], width: usize) -> DecodeResult<Vec<DataValue>> {
    let mut reader = Reader::new(payload);
    let columns = reader.var_count(2)?;
    if columns != width {
        return Err(invalid("row width differs from the header"));
    }
    let mut row = reserve(columns)?;
    for _ in 0..columns {
        row.push(reader.query(1)?);
    }
    reader.end()?;
    Ok(row)
}

#[derive(Clone, Copy)]
pub(crate) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    pub(crate) fn remaining(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn end(&self) -> DecodeResult<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(invalid("trailing data in G2 value"))
        }
    }

    pub(crate) fn take(&mut self, len: usize) -> DecodeResult<&'a [u8]> {
        let (field, rest) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| invalid("truncated G2 field"))?;
        self.0 = rest;
        Ok(field)
    }

    pub(crate) fn byte(&mut self) -> DecodeResult<u8> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn tag(&mut self, expected: u8) -> DecodeResult<()> {
        if self.byte()? == expected {
            Ok(())
        } else {
            Err(invalid("unexpected G2 tag"))
        }
    }

    pub(crate) fn u32(&mut self) -> DecodeResult<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("checked width"),
        ))
    }

    pub(crate) fn u64(&mut self) -> DecodeResult<u64> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("checked width"),
        ))
    }

    pub(crate) fn varint(&mut self) -> DecodeResult<u64> {
        let mut value = 0;
        for shift in (0..=63).step_by(7) {
            let next = self.byte()?;
            if (shift == 63 && next > 1) || (shift != 0 && next == 0) {
                return Err(invalid("invalid or noncanonical G2 count"));
            }
            value |= u64::from(next & 0x7f) << shift;
            if next < 0x80 {
                return Ok(value);
            }
        }
        Err(invalid("invalid G2 count"))
    }

    pub(crate) fn text(&mut self) -> DecodeResult<&'a str> {
        let len = self.u32()? as usize;
        self.text_bytes(len)
    }

    fn text_bytes(&mut self, len: usize) -> DecodeResult<&'a str> {
        str::from_utf8(self.take(len)?).map_err(|_| invalid("invalid UTF-8 in G2 field"))
    }

    fn var_text(&mut self) -> DecodeResult<&'a str> {
        let len = self.var_count(1)?;
        self.text_bytes(len)
    }

    fn var_count(&mut self, min_bytes_each: usize) -> DecodeResult<usize> {
        let value = self.varint()?;
        self.bound_count(value, min_bytes_each)
    }

    fn fixed_count(&mut self, min_bytes_each: usize) -> DecodeResult<usize> {
        let value = self.u32()?;
        self.bound_count(u64::from(value), min_bytes_each)
    }

    fn bound_count(&self, value: u64, min_bytes_each: usize) -> DecodeResult<usize> {
        // A count cannot admit allocations for more entries than could fit in
        // the bounded wire payload, even when the subsequent entries are bad.
        if value > (self.remaining() / min_bytes_each) as u64 {
            return Err(invalid("G2 count exceeds remaining data"));
        }
        Ok(value as usize)
    }

    fn query(&mut self, depth: usize) -> DecodeResult<DataValue> {
        check_depth(depth)?;
        Ok(match self.byte()? {
            QUERY_SCALAR => {
                let tag = self.byte()?;
                self.scalar(tag)?
            }
            QUERY_NODE => DataValue::Node(Box::new(self.node()?)),
            QUERY_EDGE => DataValue::Edge(Box::new(self.edge()?)),
            QUERY_PATH => DataValue::Path(Box::new(self.path()?)),
            QUERY_LIST => {
                let len = self.var_count(2)?;
                DataValue::List(self.list(len, |reader| reader.query(depth + 1))?)
            }
            QUERY_MAP => {
                let len = self.var_count(3)?;
                DataValue::Map(self.map(len, Self::var_text, |reader| reader.query(depth + 1))?)
            }
            _ => return Err(invalid("unsupported G2 query value tag")),
        })
    }

    fn property(&mut self, depth: usize) -> DecodeResult<DataValue> {
        check_depth(depth)?;
        let tag = self.byte()?;
        Ok(match tag {
            0x07 => {
                let len = self.fixed_count(1)?;
                DataValue::List(self.list(len, |reader| reader.property(depth + 1))?)
            }
            0x08 => {
                let len = self.fixed_count(5)?;
                DataValue::Map(
                    self.map(len, Self::property_key, |reader| reader.property(depth + 1))?,
                )
            }
            _ => self.scalar(tag)?,
        })
    }

    fn scalar(&mut self, tag: u8) -> DecodeResult<DataValue> {
        Ok(match tag {
            0x00 => DataValue::Null,
            0x01 => DataValue::Bool(match self.byte()? {
                0 => false,
                1 => true,
                _ => return Err(invalid("invalid G2 boolean")),
            }),
            0x02 => DataValue::Int(self.u64()? as i64),
            0x03 => DataValue::Float(f64::from_bits(self.u64()?)),
            0x04 => DataValue::String(self.text()?.to_owned()),
            0x05 => {
                let len = self.u32()? as usize;
                let bytes = self.take(len)?;
                let mut result = reserve(len)?;
                result.extend_from_slice(bytes);
                DataValue::Bytes(result)
            }
            0x06 => {
                let len = self.fixed_count(4)?;
                if len == 0 || len > MAX_VECTOR_DIMENSIONS {
                    return Err(invalid("invalid G2 vector dimension"));
                }
                let mut vector = reserve(len)?;
                for _ in 0..len {
                    vector.push(f32::from_bits(self.u32()?));
                }
                DataValue::Vector(vector)
            }
            _ => return Err(invalid("unsupported G2 scalar tag")),
        })
    }

    fn map(
        &mut self,
        len: usize,
        key: impl Fn(&mut Self) -> DecodeResult<&'a str>,
        value: impl Fn(&mut Self) -> DecodeResult<DataValue>,
    ) -> DecodeResult<BTreeMap<String, DataValue>> {
        let mut result = BTreeMap::new();
        let mut previous = None;
        for _ in 0..len {
            let key = key(self)?;
            if previous.is_some_and(|previous| key <= previous) {
                return Err(invalid("G2 map keys must be strictly ordered"));
            }
            previous = Some(key);
            result.insert(key.to_owned(), value(self)?);
        }
        Ok(result)
    }

    fn list(
        &mut self,
        len: usize,
        value: impl Fn(&mut Self) -> DecodeResult<DataValue>,
    ) -> DecodeResult<Vec<DataValue>> {
        let mut result = Vec::new();
        for _ in 0..len {
            // Nested counts may all refer to the same remaining input. Grow
            // a list only as its individual entries are successfully read.
            let item = value(self)?;
            result
                .try_reserve(1)
                .map_err(|_| invalid("G2 list allocation failed"))?;
            result.push(item);
        }
        Ok(result)
    }

    fn property_key(&mut self) -> DecodeResult<&'a str> {
        let len = self.u32()? as usize;
        if len > MAX_PROPERTY_KEY_BYTES {
            return Err(invalid("G2 property map key exceeds its format limit"));
        }
        self.text_bytes(len)
    }

    fn graph_id(&mut self) -> DecodeResult<u64> {
        let id = self.u64()?;
        if id == 0 {
            return Err(invalid("graph ID must be positive"));
        }
        Ok(id)
    }

    fn graph_name(&mut self) -> DecodeResult<&'a str> {
        let name = self.var_text()?;
        // Graph symbol limits match the JSON value representation.
        if name.is_empty() || name.len() > 255 || name.contains('\0') {
            return Err(invalid("invalid G2 graph name"));
        }
        Ok(name)
    }

    fn properties(&mut self) -> DecodeResult<BTreeMap<String, DataValue>> {
        let len = self.var_count(4)?;
        self.map(len, Self::graph_name, |reader| {
            let bytes = reader.var_count(1)?;
            if bytes as u64 > MAX_ENCODED_PROPERTY_BYTES {
                return Err(invalid("G2 property exceeds its format limit"));
            }
            let mut property = Self::new(reader.take(bytes)?);
            let result = property.property(1)?;
            property.end()?;
            Ok(result)
        })
    }

    fn node(&mut self) -> DecodeResult<DataNode> {
        let id = self.graph_id()?;
        let count = self.var_count(2)?;
        let mut labels = reserve(count)?;
        let mut seen = BTreeSet::new();
        for _ in 0..count {
            let label = self.graph_name()?;
            if !seen.insert(label) {
                return Err(invalid("duplicate G2 node label"));
            }
            labels.push(label.to_owned());
        }
        Ok(DataNode {
            id,
            labels,
            properties: self.properties()?,
        })
    }

    fn edge(&mut self) -> DecodeResult<DataEdge> {
        Ok(DataEdge {
            id: self.graph_id()?,
            from: self.graph_id()?,
            to: self.graph_id()?,
            kind: self.graph_name()?.to_owned(),
            properties: self.properties()?,
        })
    }

    fn path(&mut self) -> DecodeResult<DataPath> {
        // Each path item takes at least a node tag, ID and two counts.
        let count = self.var_count(11)?;
        if count.is_multiple_of(2) {
            return Err(invalid("expected alternating nodes and edges in G2 path"));
        }
        let mut nodes = reserve(count / 2 + 1)?;
        let mut edges = reserve(count / 2)?;
        self.tag(QUERY_NODE)?;
        let mut current = self.node()?;
        for _ in 0..count / 2 {
            self.tag(QUERY_EDGE)?;
            let edge = self.edge()?;
            self.tag(QUERY_NODE)?;
            let next = self.node()?;
            if (edge.from, edge.to) != (current.id, next.id)
                && (edge.to, edge.from) != (current.id, next.id)
            {
                return Err(invalid("G2 path edge does not join its neighboring nodes"));
            }
            nodes.push(current);
            edges.push(edge);
            current = next;
        }
        nodes.push(current);
        Ok(DataPath { nodes, edges })
    }
}

fn check_depth(depth: usize) -> DecodeResult<()> {
    if depth > MAX_DEPTH {
        Err(invalid("G2 data value nested too deeply"))
    } else {
        Ok(())
    }
}

fn reserve<T>(len: usize) -> DecodeResult<Vec<T>> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(len)
        .map_err(|_| invalid("G2 value allocation failed"))?;
    Ok(result)
}
