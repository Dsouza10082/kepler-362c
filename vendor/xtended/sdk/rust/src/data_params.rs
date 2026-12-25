//! Canonical inline property values for the serial JSON data pilot.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt;

use serde::ser::{Error, SerializeSeq};
use serde::{Serialize, Serializer};

use crate::data::DataParams;
use crate::data_value::{DataValue, MAX_DEPTH, MAX_PROPERTY_KEY_BYTES, MAX_VECTOR_DIMENSIONS};
use crate::hello::ValueLimits;

pub(crate) const MAX_ENCODED_PROPERTY_BYTES: u64 = 16 << 20;

#[derive(Serialize)]
struct Tagged<T> {
    t: &'static str,
    v: T,
}

pub(crate) struct Parameters<'a> {
    params: &'a DataParams,
    limits: &'a ValueLimits,
    streams: Option<&'a BTreeMap<&'a str, u32>>,
}

impl<'a> Parameters<'a> {
    pub(crate) fn new(params: &'a DataParams, limits: &'a ValueLimits) -> Self {
        Self {
            params,
            limits,
            streams: None,
        }
    }

    pub(crate) fn with_streams(mut self, streams: &'a BTreeMap<&'a str, u32>) -> Self {
        self.streams = Some(streams);
        self
    }
}

impl Serialize for Parameters<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Tagged {
            t: "map",
            v: ParameterEntries(self),
        }
        .serialize(serializer)
    }
}

struct ParameterEntries<'a>(&'a Parameters<'a>);

impl Serialize for ParameterEntries<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut entries = serializer.serialize_seq(Some(self.0.params.len()))?;
        for (name, value) in self.0.params {
            if let Some(id) = self
                .0
                .streams
                .and_then(|streams| streams.get(name.as_str()))
            {
                entries.serialize_element(&Entry {
                    k: name,
                    v: StreamMarker {
                        t: "stream",
                        id: id.to_string(),
                    },
                })?;
                continue;
            }
            let budget = ValueBudget::new(self.0.limits);
            // The outer map is request metadata. Each property gets its own
            // limits, and the frame writer bounds the parameter names.
            entries.serialize_element(&Entry {
                k: name,
                v: Property {
                    value,
                    budget: &budget,
                    depth: 1,
                },
            })?;
        }
        entries.end()
    }
}

#[derive(Serialize)]
struct Entry<'a, V> {
    k: &'a str,
    v: V,
}

#[derive(Serialize)]
struct StreamMarker {
    t: &'static str,
    id: String,
}

struct ValueBudget<'a> {
    limits: &'a ValueLimits,
    bytes: Cell<u64>,
    elements: Cell<u64>,
}

impl<'a> ValueBudget<'a> {
    fn new(limits: &'a ValueLimits) -> Self {
        Self {
            limits,
            bytes: Cell::new(limits.max_value_bytes.min(MAX_ENCODED_PROPERTY_BYTES)),
            elements: Cell::new(limits.max_value_elements),
        }
    }

    fn debit<E: Error>(balance: &Cell<u64>, cost: u64, message: &'static str) -> Result<(), E> {
        let remaining = balance
            .get()
            .checked_sub(cost)
            .ok_or_else(|| E::custom(message))?;
        balance.set(remaining);
        Ok(())
    }

    fn spend_bytes<E: Error>(&self, cost: u64) -> Result<(), E> {
        Self::debit(
            &self.bytes,
            cost,
            "parameter exceeds its encoded value limit",
        )
    }

    fn spend_elements<E: Error>(&self, count: usize) -> Result<(), E> {
        Self::debit(
            &self.elements,
            count as u64,
            "parameter exceeds its collection element limit",
        )
    }

    fn spend_property<E: Error>(&self, value: &DataValue, depth: u64) -> Result<(), E> {
        if depth > self.limits.max_depth.min(MAX_DEPTH as u64) {
            return Err(E::custom("parameter exceeds its value depth limit"));
        }
        // Measure the G2 value, including tags and length prefixes. The JSON
        // frame writer independently measures the size of the JSON encoding.
        let size = match value {
            DataValue::Null => 1,
            DataValue::Bool(_) => 2,
            DataValue::Int(_) | DataValue::Float(_) => 9,
            DataValue::String(text) => 5 + text.len() as u64,
            DataValue::Bytes(bytes) => 5 + bytes.len() as u64,
            DataValue::Vector(vector) => {
                if vector.is_empty()
                    || vector.len() as u64
                        > self
                            .limits
                            .max_vector_dimensions
                            .min(MAX_VECTOR_DIMENSIONS as u64)
                {
                    return Err(E::custom("parameter vector dimension is out of bounds"));
                }
                5 + 4 * vector.len() as u64
            }
            DataValue::List(items) => {
                self.spend_bytes(5)?;
                return self.spend_elements(items.len());
            }
            DataValue::Map(entries) => {
                self.spend_bytes(5)?;
                return self.spend_elements(entries.len());
            }
            DataValue::Node(_) | DataValue::Edge(_) | DataValue::Path(_) => {
                return Err(E::custom("graph values cannot be parameters"));
            }
        };
        self.spend_bytes(size)
    }

    fn spend_key<E: Error>(&self, key: &str) -> Result<(), E> {
        let bytes = key.len() as u64;
        if bytes
            > self
                .limits
                .max_map_key_bytes
                .min(MAX_PROPERTY_KEY_BYTES as u64)
        {
            return Err(E::custom("parameter map key exceeds its byte limit"));
        }
        self.spend_bytes(4 + bytes)
    }
}

pub(crate) fn encode_g2(
    value: &DataValue,
    limits: &ValueLimits,
    upload_remaining: u64,
) -> Result<Vec<u8>, serde_json::Error> {
    let budget = ValueBudget::new(limits);
    let initial_bytes = budget.bytes.get();
    measure_g2(value, &budget, 1)?;
    let size = initial_bytes - budget.bytes.get();
    if size > upload_remaining {
        return Err(serde_json::Error::custom(
            "fragmented parameters exceed their aggregate encoded value limit",
        ));
    }

    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size as usize).map_err(|_| {
        serde_json::Error::custom("could not allocate the encoded fragmented parameter")
    })?;
    append_g2(&mut bytes, value);
    debug_assert_eq!(bytes.len() as u64, size);
    Ok(bytes)
}

fn measure_g2(
    value: &DataValue,
    budget: &ValueBudget<'_>,
    depth: u64,
) -> Result<(), serde_json::Error> {
    budget.spend_property(value, depth)?;
    match value {
        DataValue::List(items) => {
            for item in items {
                measure_g2(item, budget, depth + 1)?;
            }
        }
        DataValue::Map(entries) => {
            for (key, item) in entries {
                budget.spend_key(key)?;
                measure_g2(item, budget, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn append_length(bytes: &mut Vec<u8>, length: usize) {
    // The encoder measures and bounds these lengths before writing.
    bytes.extend_from_slice(&(length as u32).to_le_bytes());
}

fn append_g2(bytes: &mut Vec<u8>, value: &DataValue) {
    // Tags match value.Kind. Lengths and scalar bits use little endian.
    match value {
        DataValue::Null => bytes.push(0x00),
        DataValue::Bool(value) => bytes.extend_from_slice(&[0x01, u8::from(*value)]),
        DataValue::Int(value) => {
            bytes.push(0x02);
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        DataValue::Float(value) => {
            bytes.push(0x03);
            bytes.extend_from_slice(&value.to_bits().to_le_bytes());
        }
        DataValue::String(value) => {
            bytes.push(0x04);
            append_length(bytes, value.len());
            bytes.extend_from_slice(value.as_bytes());
        }
        DataValue::Bytes(value) => {
            bytes.push(0x05);
            append_length(bytes, value.len());
            bytes.extend_from_slice(value);
        }
        DataValue::Vector(value) => {
            bytes.push(0x06);
            append_length(bytes, value.len());
            for component in value {
                bytes.extend_from_slice(&component.to_bits().to_le_bytes());
            }
        }
        DataValue::List(items) => {
            bytes.push(0x07);
            append_length(bytes, items.len());
            for item in items {
                append_g2(bytes, item);
            }
        }
        DataValue::Map(entries) => {
            bytes.push(0x08);
            append_length(bytes, entries.len());
            // BTreeMap's string order is the UTF-8 byte order used by G2.
            for (key, item) in entries {
                append_length(bytes, key.len());
                bytes.extend_from_slice(key.as_bytes());
                append_g2(bytes, item);
            }
        }
        DataValue::Node(_) | DataValue::Edge(_) | DataValue::Path(_) => {
            unreachable!("G2 size validation allows only property values")
        }
    }
}

#[derive(Clone, Copy)]
struct Property<'a> {
    value: &'a DataValue,
    budget: &'a ValueBudget<'a>,
    depth: u64,
}

impl Serialize for Property<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.budget.spend_property(self.value, self.depth)?;
        match self.value {
            DataValue::Bytes(bytes) => Bytes {
                base64: Base64(bytes),
                t: "bytes",
            }
            .serialize(serializer),
            DataValue::Vector(vector) => Vector {
                bits: VectorBits(vector),
                t: "vector",
            }
            .serialize(serializer),
            DataValue::List(items) => Tagged {
                t: "list",
                v: PropertyList {
                    items,
                    parent: *self,
                },
            }
            .serialize(serializer),
            DataValue::Map(entries) => Tagged {
                t: "map",
                v: PropertyMap {
                    entries,
                    parent: *self,
                },
            }
            .serialize(serializer),
            _ => self.value.serialize(serializer),
        }
    }
}

impl<'a> Property<'a> {
    fn child(self, value: &'a DataValue) -> Self {
        Self {
            value,
            depth: self.depth + 1,
            ..self
        }
    }
}

struct PropertyList<'a> {
    items: &'a [DataValue],
    parent: Property<'a>,
}

impl Serialize for PropertyList<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut list = serializer.serialize_seq(Some(self.items.len()))?;
        for item in self.items {
            list.serialize_element(&self.parent.child(item))?;
        }
        list.end()
    }
}

struct PropertyMap<'a> {
    entries: &'a DataParams,
    parent: Property<'a>,
}

impl Serialize for PropertyMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let budget = self.parent.budget;
        let mut map = serializer.serialize_seq(Some(self.entries.len()))?;
        for (key, value) in self.entries {
            budget.spend_key(key)?;
            map.serialize_element(&Entry {
                k: key,
                v: self.parent.child(value),
            })?;
        }
        map.end()
    }
}

#[derive(Serialize)]
struct Vector<'a> {
    bits: VectorBits<'a>,
    t: &'static str,
}

struct VectorBits<'a>(&'a [f32]);

impl Serialize for VectorBits<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct Component(f32);

        impl Serialize for Component {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(&format_args!("{:08x}", self.0.to_bits()))
            }
        }

        let mut bits = serializer.serialize_seq(Some(self.0.len()))?;
        for &component in self.0 {
            bits.serialize_element(&Component(component))?;
        }
        bits.end()
    }
}

#[derive(Serialize)]
struct Bytes<'a> {
    base64: Base64<'a>,
    t: &'static str,
}

pub(crate) struct Base64<'a>(pub(crate) &'a [u8]);

impl Serialize for Base64<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // The JSON serializer writes Display fragments into the frame
        // buffer instead of allocating the complete base64 string.
        serializer.collect_str(self)
    }
}

impl fmt::Display for Base64<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const DIGITS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut encoded = [0; 1024];
        let (output, _) = encoded.as_chunks_mut::<4>();
        for block in self.0.chunks(3 * output.len()) {
            let (triples, remainder) = block.as_chunks::<3>();
            for (&[a, b, c], digits) in triples.iter().zip(output.iter_mut()) {
                *digits = [
                    DIGITS[usize::from(a >> 2)],
                    DIGITS[usize::from((a & 3) << 4 | b >> 4)],
                    DIGITS[usize::from((b & 15) << 2 | c >> 6)],
                    DIGITS[usize::from(c & 63)],
                ];
            }
            let mut groups = triples.len();
            if let Some((&a, tail)) = remainder.split_first() {
                let b = tail.first().copied().unwrap_or(0);
                output[groups] = [
                    DIGITS[usize::from(a >> 2)],
                    DIGITS[usize::from((a & 3) << 4 | b >> 4)],
                    if tail.is_empty() {
                        b'='
                    } else {
                        DIGITS[usize::from((b & 15) << 2)]
                    },
                    b'=',
                ];
                groups += 1;
            }
            f.write_str(str::from_utf8(output[..groups].as_flattened()).expect("base64 is ASCII"))?;
        }
        Ok(())
    }
}
