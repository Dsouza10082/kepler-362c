//! Serial data-pilot requests and reports for online maintenance.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::Path;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::ConnectionError;
use crate::control::{JsonReply, json_object};
use crate::data::{self, Decimal};
use crate::g2_data::{boolean, counter, expect_map, field, read_map, string};
use crate::g2_rows::Reader;

const MAX_PATH_BYTES: usize = 4096;
const MAX_PAYLOAD_BYTES: usize = 16 << 10;
const MAX_CHECK_CATEGORIES: usize = 16;
const MAX_CHECK_METRICS: usize = 32;
// JSON escapes can use six bytes per path byte. Serialization is bounded
// before checking the raw payload against the bridge's smaller body limit.
const MAX_REQUEST_FRAME_BYTES: u32 = 6 * MAX_PATH_BYTES as u32 + 256;
pub(crate) const MAX_REPLY_FRAME_BYTES: u32 = 18 << 10;
pub(crate) const MAX_EXPORT_LINE_BYTES: i64 = 1 << 30;

/// A summary of the durable image and manifest published by the bridge.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupSummary {
    pub uuid: String,
    #[serde(deserialize_with = "data::decimal")]
    pub commit_id: u64,
    #[serde(deserialize_with = "data::decimal")]
    pub page_count: u64,
    #[serde(deserialize_with = "data::decimal")]
    pub image_bytes: u64,
    #[serde(deserialize_with = "data::decimal")]
    pub chunk_bytes: u64,
    #[serde(deserialize_with = "data::decimal")]
    pub chunk_count: u64,
    pub sha256: String,
    pub format_revision: u16,
    pub engine_revision: String,
}

/// The checks executed on a durable snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckLevel {
    /// Physical structure, page ownership and counts.
    Structural,
    /// Structural checks plus graph, property-index and text verification.
    Full,
}

/// A memory override for an online check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CheckOptions {
    /// Working memory in bytes. Omission or zero selects the engine default.
    pub memory_bytes: Option<i64>,
}

/// The reported problem in one check category.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckProblem {
    pub category: String,
    pub message: String,
}

/// A finished check, including any problems found on its durable snapshot.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckReport {
    pub level: CheckLevel,
    #[serde(deserialize_with = "data::decimal")]
    pub commit_id: u64,
    #[serde(deserialize_with = "counts")]
    pub counts: BTreeMap<String, BTreeMap<String, u64>>,
    pub problems: Vec<CheckProblem>,
    pub ok: bool,
}

/// LTX1 serialization options for an online export.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportOptions {
    /// Maximum line body in bytes, up to 1 GiB. Omission or zero uses 64 MiB.
    pub max_line_bytes: Option<i64>,
}

/// An index excluded from the exported declarations.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportOmittedIndex {
    #[serde(deserialize_with = "data::decimal")]
    pub id: u64,
    #[serde(default, deserialize_with = "data::present")]
    pub name: Option<String>,
    pub reason: String,
}

/// Counts and digests of a published LTX1 document.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportReport {
    #[serde(deserialize_with = "data::decimal")]
    pub nodes: u64,
    #[serde(deserialize_with = "data::decimal")]
    pub edges: u64,
    #[serde(deserialize_with = "data::decimal")]
    pub indexes: u64,
    pub omitted_indexes: Vec<ExportOmittedIndex>,
    pub sha256: String,
    pub logical_digest: String,
}

#[derive(Serialize)]
pub(crate) struct BackupRequest<'a> {
    pub(crate) path: &'a str,
}

#[derive(Serialize)]
pub(crate) struct CheckRequest {
    pub(crate) level: CheckLevel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) memory_bytes: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct ExportRequest<'a> {
    pub(crate) path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_line_bytes: Option<i64>,
}

pub(crate) fn destination_path(path: &Path) -> Result<&str, ConnectionError> {
    path.to_str()
        .filter(|text| {
            path.is_absolute() && text.len() <= MAX_PATH_BYTES && !text.as_bytes().contains(&0)
        })
        .ok_or(ConnectionError::InvalidMaintenanceArgument(
            "destination must be an absolute UTF-8 path of at most 4096 bytes",
        ))
}

pub(crate) fn encode(
    id: &str,
    kind: &'static str,
    payload: impl Serialize,
) -> Result<Vec<u8>, ConnectionError> {
    let frame = data::encode(id, kind, payload, MAX_REQUEST_FRAME_BYTES)
        .map_err(ConnectionError::ControlEncode)?;
    let encoded: JsonReply<'_> =
        json_object(&frame).map_err(ConnectionError::InvalidMaintenanceArgument)?;
    if encoded.payload.get().len() > MAX_PAYLOAD_BYTES {
        return Err(ConnectionError::InvalidMaintenanceArgument(
            "encoded maintenance payload exceeds 16 KiB",
        ));
    }
    Ok(frame)
}

pub(crate) fn backup_end(body: &[u8]) -> Result<BackupSummary, &'static str> {
    validate_backup_summary(report_body(body)?)
}

pub(crate) fn backup_end_g2(body: &[u8]) -> Result<BackupSummary, &'static str> {
    if body.len() > MAX_PAYLOAD_BYTES {
        return Err("maintenance report exceeds 16 KiB");
    }
    let report = decode_g2_backup_summary(body).map_err(|_| "invalid G2 backup summary")?;
    validate_backup_summary(report)
}

fn validate_backup_summary(report: BackupSummary) -> Result<BackupSummary, &'static str> {
    if !data::lower_hex(&report.uuid, 32) || !data::lower_hex(&report.sha256, 64) {
        return Err("invalid backup UUID or image digest");
    }
    Ok(report)
}

fn decode_g2_backup_summary(body: &[u8]) -> Result<BackupSummary, ConnectionError> {
    let mut input = Reader::new(body);
    expect_map(&mut input, 9)?;
    let report = BackupSummary {
        chunk_bytes: field(&mut input, "chunk_bytes", counter)?,
        chunk_count: field(&mut input, "chunk_count", counter)?,
        commit_id: field(&mut input, "commit_id", counter)?,
        engine_revision: field(&mut input, "engine_revision", string)?.to_owned(),
        format_revision: field(&mut input, "format_revision", |input| {
            input.tag(2)?;
            u16::try_from(input.u64()?).map_err(|_| data::invalid("invalid G2 format revision"))
        })?,
        image_bytes: field(&mut input, "image_bytes", counter)?,
        page_count: field(&mut input, "page_count", counter)?,
        sha256: field(&mut input, "sha256", string)?.to_owned(),
        uuid: field(&mut input, "uuid", string)?.to_owned(),
    };
    input.end()?;
    Ok(report)
}

pub(crate) fn check_end(level: CheckLevel, body: &[u8]) -> Result<CheckReport, &'static str> {
    validate_check_report(level, report_body(body)?)
}

pub(crate) fn check_end_g2(level: CheckLevel, body: &[u8]) -> Result<CheckReport, &'static str> {
    if body.len() > MAX_PAYLOAD_BYTES {
        return Err("maintenance report exceeds 16 KiB");
    }
    let report = decode_g2_check_report(body).map_err(|_| "invalid G2 check report")?;
    validate_check_report(level, report)
}

fn validate_check_report(
    level: CheckLevel,
    report: CheckReport,
) -> Result<CheckReport, &'static str> {
    if report.level != level || report.ok != report.problems.is_empty() {
        return Err("inconsistent check report");
    }
    Ok(report)
}

fn decode_g2_check_report(body: &[u8]) -> Result<CheckReport, ConnectionError> {
    let mut input = Reader::new(body);
    expect_map(&mut input, 5)?;
    let commit_id = field(&mut input, "commit_id", counter)?;
    let counts = field(&mut input, "counts", |input| {
        read_check_map(input, MAX_CHECK_CATEGORIES, |input| {
            read_check_map(input, MAX_CHECK_METRICS, counter)
        })
    })?;
    let level = match field(&mut input, "level", string)? {
        "full" => CheckLevel::Full,
        "structural" => CheckLevel::Structural,
        _ => return Err(data::invalid("unknown G2 check level")),
    };
    let ok = field(&mut input, "ok", boolean)?;
    let problems = field(&mut input, "problems", read_check_problems)?;
    input.end()?;
    Ok(CheckReport {
        level,
        commit_id,
        counts,
        problems,
        ok,
    })
}

fn read_check_map<T>(
    input: &mut Reader<'_>,
    max: usize,
    read: impl Fn(&mut Reader<'_>) -> Result<T, ConnectionError>,
) -> Result<BTreeMap<String, T>, ConnectionError> {
    let count = read_map(input)?;
    if count > max {
        return Err(data::invalid("too many G2 check map entries"));
    }
    let mut previous = None;
    let mut entries = BTreeMap::new();
    for _ in 0..count {
        let key = input.text()?;
        if previous.is_some_and(|previous| key <= previous) {
            return Err(data::invalid("unordered or duplicate G2 check map key"));
        }
        previous = Some(key);
        entries.insert(key.to_owned(), read(input)?);
    }
    Ok(entries)
}

fn read_check_problems(input: &mut Reader<'_>) -> Result<Vec<CheckProblem>, ConnectionError> {
    input.tag(7)?;
    let count = input.u32()? as usize;
    if count > MAX_CHECK_CATEGORIES {
        return Err(data::invalid("too many G2 check problems"));
    }
    let mut problems = Vec::new();
    problems
        .try_reserve_exact(count)
        .map_err(|_| ConnectionError::DataResultLimit)?;
    for _ in 0..count {
        expect_map(input, 2)?;
        problems.push(CheckProblem {
            category: field(input, "category", string)?.to_owned(),
            message: field(input, "message", string)?.to_owned(),
        });
    }
    Ok(problems)
}

pub(crate) fn export_end(body: &[u8]) -> Result<ExportReport, &'static str> {
    validate_export_report(report_body(body)?)
}

pub(crate) fn export_end_g2(body: &[u8]) -> Result<ExportReport, &'static str> {
    if body.len() > MAX_PAYLOAD_BYTES {
        return Err("maintenance report exceeds 16 KiB");
    }
    let report = decode_g2_export_report(body).map_err(|_| "invalid G2 export report")?;
    validate_export_report(report)
}

fn validate_export_report(report: ExportReport) -> Result<ExportReport, &'static str> {
    if !data::lower_hex(&report.sha256, 64) || !data::lower_hex(&report.logical_digest, 64) {
        return Err("invalid export file or logical digest");
    }
    Ok(report)
}

fn decode_g2_export_report(body: &[u8]) -> Result<ExportReport, ConnectionError> {
    let mut input = Reader::new(body);
    expect_map(&mut input, 6)?;
    let report = ExportReport {
        edges: field(&mut input, "edges", counter)?,
        indexes: field(&mut input, "indexes", counter)?,
        logical_digest: field(&mut input, "logical_digest", string)?.to_owned(),
        nodes: field(&mut input, "nodes", counter)?,
        omitted_indexes: field(&mut input, "omitted_indexes", read_omitted_indexes)?,
        sha256: field(&mut input, "sha256", string)?.to_owned(),
    };
    input.end()?;
    Ok(report)
}

fn read_omitted_indexes(
    input: &mut Reader<'_>,
) -> Result<Vec<ExportOmittedIndex>, ConnectionError> {
    // A map header, a decimal id and a reason string. The name can be absent.
    const MIN_ITEM_BYTES: usize = 5 + (4 + 2 + 6) + (4 + 6 + 5);
    input.tag(7)?;
    let count = input.u32()? as usize;
    if count > input.remaining() / MIN_ITEM_BYTES {
        return Err(data::invalid("invalid G2 omitted index count"));
    }
    let mut indexes = Vec::new();
    indexes
        .try_reserve_exact(count)
        .map_err(|_| ConnectionError::DataResultLimit)?;
    for _ in 0..count {
        let entries = read_map(input)?;
        if !matches!(entries, 2 | 3) {
            return Err(data::invalid("invalid G2 omitted index fields"));
        }
        let id = field(input, "id", counter)?;
        let name = if entries == 3 {
            Some(field(input, "name", string)?.to_owned())
        } else {
            None
        };
        indexes.push(ExportOmittedIndex {
            id,
            name,
            reason: field(input, "reason", string)?.to_owned(),
        });
    }
    Ok(indexes)
}

fn report_body<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, &'static str> {
    if body.len() > MAX_PAYLOAD_BYTES {
        return Err("maintenance report exceeds 16 KiB");
    }
    json_object(body)
}

#[derive(Deserialize)]
#[serde(transparent, bound(deserialize = "T: Deserialize<'de>"))]
struct UniqueMap<T>(#[serde(deserialize_with = "unique_map")] BTreeMap<String, T>);

fn unique_map<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> Result<BTreeMap<String, T>, D::Error> {
    struct Unique<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Unique<T> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object with unique check field names")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut access: M) -> Result<Self::Value, M::Error> {
            let mut map = BTreeMap::new();
            while let Some((key, entry)) = access.next_entry()? {
                if map.insert(key, entry).is_some() {
                    return Err(serde::de::Error::custom("duplicate check report field"));
                }
            }
            Ok(map)
        }
    }
    de.deserialize_map(Unique(PhantomData))
}

fn counts<'de, D: Deserializer<'de>>(
    de: D,
) -> Result<BTreeMap<String, BTreeMap<String, u64>>, D::Error> {
    let UniqueMap(categories) = UniqueMap::<UniqueMap<Decimal>>::deserialize(de)?;
    Ok(categories
        .into_iter()
        .map(|(category, UniqueMap(metrics))| {
            let metrics = metrics
                .into_iter()
                .map(|(name, Decimal(counter))| (name, counter))
                .collect();
            (category, metrics)
        })
        .collect())
}
