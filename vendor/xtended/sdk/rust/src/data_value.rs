//! Typed values returned by the serial JSON pilot.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer};
use serde_json::Error;
use serde_json::value::RawValue;

use crate::data::{decimal, lower_hex};

pub(crate) const MAX_DEPTH: usize = 64;
const MAX_GRAPH_NAME_BYTES: usize = 255;
pub(crate) const MAX_PROPERTY_KEY_BYTES: usize = 64 << 10;
pub(crate) const MAX_VECTOR_DIMENSIONS: usize = 65_535;

/// An inline query result or property parameter.
///
/// Float and vector values preserve their IEEE-754 bits. The SDK encodes
/// inline property parameters and decodes graph values from result frames.
/// The generic Serde representation supports scalars.
#[derive(Debug, Clone, PartialEq)]
pub enum DataValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Bytes(Vec<u8>),
    Vector(Vec<f32>),
    List(Vec<DataValue>),
    Map(BTreeMap<String, DataValue>),
    Node(Box<DataNode>),
    Edge(Box<DataEdge>),
    Path(Box<DataPath>),
}

/// A graph node with its exact ID, labels in engine order and properties.
#[derive(Debug, Clone, PartialEq)]
pub struct DataNode {
    pub id: u64,
    pub labels: Vec<String>,
    pub properties: BTreeMap<String, DataValue>,
}

/// An edge with its stored direction, regardless of traversal direction.
#[derive(Debug, Clone, PartialEq)]
pub struct DataEdge {
    pub id: u64,
    pub from: u64,
    pub to: u64,
    pub kind: String,
    pub properties: BTreeMap<String, DataValue>,
}

/// A nonempty traversal. Edge `i` joins nodes `i` and `i + 1`.
#[derive(Debug, Clone, PartialEq)]
pub struct DataPath {
    pub nodes: Vec<DataNode>,
    pub edges: Vec<DataEdge>,
}

impl DataValue {
    pub(crate) fn from_wire(value: &RawValue) -> Result<Self, Error> {
        decode(value, Domain::Query, 1)
    }
}

impl<'de> Deserialize<'de> for DataValue {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "t", rename_all = "lowercase", deny_unknown_fields)]
        enum Scalar {
            Null {},
            Bool {
                v: bool,
            },
            Int {
                #[serde(deserialize_with = "decimal")]
                v: i64,
            },
            Float {
                bits: String,
            },
            String {
                v: String,
            },
        }
        Ok(match Scalar::deserialize(de)? {
            Scalar::Null {} => Self::Null,
            Scalar::Bool { v } => Self::Bool(v),
            Scalar::Int { v } => Self::Int(v),
            Scalar::Float { bits } => {
                if !lower_hex(&bits, 16) {
                    return Err(serde::de::Error::custom("invalid float bits"));
                }
                Self::Float(f64::from_bits(
                    u64::from_str_radix(&bits, 16).expect("checked hex"),
                ))
            }
            Scalar::String { v } => Self::String(v),
        })
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Tag {
    Null,
    Bool,
    Int,
    Float,
    String,
    Bytes,
    Vector,
    List,
    Map,
    #[serde(rename = "qlist")]
    QueryList,
    #[serde(rename = "qmap")]
    QueryMap,
    Node,
    Edge,
    Path,
}

#[derive(Deserialize)]
struct TagProbe {
    t: Tag,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WithValue<T> {
    t: Tag,
    v: T,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireVector<'a> {
    #[serde(rename = "t")]
    _tag: Tag,
    #[serde(borrow)]
    bits: Vec<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WithBase64<'a> {
    #[serde(rename = "t")]
    _tag: Tag,
    base64: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry<'a> {
    k: String,
    #[serde(borrow)]
    v: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireNode<'a> {
    t: Tag,
    #[serde(deserialize_with = "positive_id")]
    id: u64,
    labels: Vec<String>,
    #[serde(borrow)]
    props: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireEdge<'a> {
    t: Tag,
    #[serde(deserialize_with = "positive_id")]
    id: u64,
    #[serde(deserialize_with = "positive_id")]
    from: u64,
    #[serde(deserialize_with = "positive_id")]
    to: u64,
    #[serde(rename = "type")]
    kind: String,
    #[serde(borrow)]
    props: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WirePath<'a> {
    #[serde(rename = "t")]
    _tag: Tag,
    #[serde(borrow)]
    items: Vec<&'a RawValue>,
}

#[derive(Clone, Copy)]
enum Domain {
    Query,
    Property,
}

// Read only one logical level at a time. Serde's raw JSON scanner retains
// nested values as slices and avoids imposing its structural recursion limit
// on legal values at the engine's logical depth limit.
fn decode(wire: &RawValue, domain: Domain, depth: usize) -> Result<DataValue, Error> {
    if depth > MAX_DEPTH {
        return Err(invalid("data value nested too deeply"));
    }
    let text = wire.get();
    let TagProbe { t } = parse_object(text)?;
    Ok(match (t, domain) {
        (Tag::Null | Tag::Bool | Tag::Int | Tag::Float | Tag::String, _) => {
            serde_json::from_str(text)?
        }
        (Tag::Bytes, _) => {
            let bytes = serde_json::from_str::<WithBase64<'_>>(text)?.base64;
            DataValue::Bytes(decode_base64(bytes)?)
        }
        (Tag::Vector, _) => DataValue::Vector(vector(text)?),
        (Tag::QueryList, Domain::Query) | (Tag::List, Domain::Property) => {
            let list: WithValue<Vec<&RawValue>> = serde_json::from_str(text)?;
            let values = list
                .v
                .into_iter()
                .map(|value| decode(value, domain, depth + 1))
                .collect::<Result<_, _>>()?;
            DataValue::List(values)
        }
        (Tag::QueryMap, Domain::Query) | (Tag::Map, Domain::Property) => {
            DataValue::Map(map(wire, t, domain, depth + 1, false)?)
        }
        (Tag::Node, Domain::Query) => DataValue::Node(Box::new(node(wire)?)),
        (Tag::Edge, Domain::Query) => DataValue::Edge(Box::new(edge(wire)?)),
        (Tag::Path, Domain::Query) => DataValue::Path(Box::new(path(wire)?)),
        _ => return Err(invalid("data value tag does not match its wire domain")),
    })
}

fn node(wire: &RawValue) -> Result<DataNode, Error> {
    let node: WireNode<'_> = parse_object(wire.get())?;
    if node.t != Tag::Node {
        return Err(invalid("expected a node"));
    }
    let mut labels = BTreeSet::new();
    for label in &node.labels {
        graph_name(label)?;
        if !labels.insert(label) {
            return Err(invalid("duplicate node label"));
        }
    }
    Ok(DataNode {
        id: node.id,
        labels: node.labels,
        properties: properties(node.props)?,
    })
}

fn edge(wire: &RawValue) -> Result<DataEdge, Error> {
    let edge: WireEdge<'_> = parse_object(wire.get())?;
    if edge.t != Tag::Edge {
        return Err(invalid("expected an edge"));
    }
    graph_name(&edge.kind)?;
    Ok(DataEdge {
        id: edge.id,
        from: edge.from,
        to: edge.to,
        kind: edge.kind,
        properties: properties(edge.props)?,
    })
}

fn path(wire: &RawValue) -> Result<DataPath, Error> {
    let WirePath { items, .. } = serde_json::from_str(wire.get())?;
    if items.len().is_multiple_of(2) {
        return Err(invalid("expected alternating nodes and edges in path"));
    }
    let mut result = DataPath {
        nodes: Vec::with_capacity(items.len() / 2 + 1),
        edges: Vec::with_capacity(items.len() / 2),
    };
    let mut current = node(items[0])?;
    let (segments, _) = items[1..].as_chunks::<2>();
    for &[link, next] in segments {
        let link = edge(link)?;
        let next = node(next)?;
        if (link.from, link.to) != (current.id, next.id)
            && (link.to, link.from) != (current.id, next.id)
        {
            return Err(invalid("path edge does not join its neighboring nodes"));
        }
        result.nodes.push(current);
        result.edges.push(link);
        current = next;
    }
    result.nodes.push(current);
    Ok(result)
}

fn properties(wire: &RawValue) -> Result<BTreeMap<String, DataValue>, Error> {
    map(wire, Tag::Map, Domain::Property, 1, true)
}

fn map(
    wire: &RawValue,
    tag: Tag,
    domain: Domain,
    item_depth: usize,
    graph_keys: bool,
) -> Result<BTreeMap<String, DataValue>, Error> {
    let entries: WithValue<Vec<&RawValue>> = parse_object(wire.get())?;
    if entries.t != tag {
        return Err(invalid("unexpected map tag"));
    }
    let mut result = BTreeMap::new();
    for item in entries.v {
        let Entry { k, v } = parse_object(item.get())?;
        if result.last_key_value().is_some_and(|(last, _)| &k <= last) {
            return Err(invalid("map keys must be strictly ordered"));
        }
        if graph_keys {
            graph_name(&k)?;
        } else if matches!(domain, Domain::Property) && k.len() > MAX_PROPERTY_KEY_BYTES {
            return Err(invalid("property map key exceeds its format limit"));
        }
        result.insert(k, decode(v, domain, item_depth)?);
    }
    Ok(result)
}

fn vector(text: &str) -> Result<Vec<f32>, Error> {
    let WireVector { bits, .. } = serde_json::from_str(text)?;
    if bits.is_empty() || bits.len() > MAX_VECTOR_DIMENSIONS {
        return Err(invalid("invalid vector dimension"));
    }
    bits.into_iter()
        .map(|part| hex_bits(part, 8).map(|bits| f32::from_bits(bits as u32)))
        .collect()
}

fn hex_bits(text: &str, digits: usize) -> Result<u64, Error> {
    if !lower_hex(text, digits) {
        return Err(invalid("invalid floating-point bits"));
    }
    u64::from_str_radix(text, 16).map_err(|_| invalid("invalid floating-point bits"))
}

fn positive_id<'de, D: Deserializer<'de>>(de: D) -> Result<u64, D::Error> {
    let id = decimal(de)?;
    if id == 0 {
        return Err(serde::de::Error::custom("graph ID must be positive"));
    }
    Ok(id)
}

fn graph_name(name: &str) -> Result<(), Error> {
    if name.is_empty() || name.len() > MAX_GRAPH_NAME_BYTES || name.contains('\0') {
        return Err(invalid("invalid graph name"));
    }
    Ok(())
}

fn decode_base64(text: &str) -> Result<Vec<u8>, Error> {
    let mut output = Vec::new();
    append_base64(text, &mut output, usize::MAX)?;
    Ok(output)
}

pub(crate) fn append_base64(
    text: &str,
    output: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<(), Error> {
    let (groups, remainder) = text.as_bytes().as_chunks::<4>();
    let malformed = || invalid("invalid canonical base64");
    if !remainder.is_empty() {
        return Err(malformed());
    }
    let padding = text
        .bytes()
        .rev()
        .take(2)
        .take_while(|&b| b == b'=')
        .count();
    let decoded_len = groups.len() * 3 - padding;
    if decoded_len > max_bytes {
        return Err(invalid("base64 exceeds its decoded length limit"));
    }
    output
        .try_reserve_exact(decoded_len)
        .map_err(|_| invalid("base64 allocation failed"))?;
    let start = output.len();
    let decoded = (|| {
        for (i, &[first, second, third, fourth]) in groups.iter().enumerate() {
            let a = base64_digit(first).ok_or_else(malformed)?;
            let b = base64_digit(second).ok_or_else(malformed)?;
            let last = i + 1 == groups.len();
            output.push((a << 2) | (b >> 4));
            if last && third == b'=' && fourth == b'=' && b & 0x0f == 0 {
                continue;
            }
            let c = base64_digit(third).ok_or_else(malformed)?;
            output.push((b << 4) | (c >> 2));
            if last && fourth == b'=' && c & 0x03 == 0 {
                continue;
            }
            let d = base64_digit(fourth).ok_or_else(malformed)?;
            output.push((c << 6) | d);
        }
        Ok(())
    })();
    if decoded.is_err() {
        output.truncate(start);
    }
    decoded
}

fn base64_digit(byte: u8) -> Option<u8> {
    Some(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    })
}

fn parse_object<'a, T: Deserialize<'a>>(text: &'a str) -> Result<T, Error> {
    if !text.trim_ascii_start().starts_with('{') {
        return Err(invalid("expected a data value object"));
    }
    serde_json::from_str(text)
}

fn invalid(message: &'static str) -> Error {
    serde::de::Error::custom(message)
}
