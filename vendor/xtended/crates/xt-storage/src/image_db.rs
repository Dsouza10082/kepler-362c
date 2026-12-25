//! Image databases (spec-mãe §4.3, desenho 03b §7): short-lived tacdb files
//! that carry the active definitional revisions of an `.xtimg`, as
//! `:KnowledgeItem` nodes with their ACTIVE revision. They live in temporary
//! directories, never inside `<data_root>/<agent_id>/`, and only this module
//! opens them.

use std::collections::BTreeSet;
use std::path::Path;

use tacdb::launch::{LaunchOptions, Sha256};
use tacdb::{Connection, ConnectionOptions, DataParams, DataValue, ExportOptions, Transaction};
use xt_domain::ids::AgentId;
use xt_domain::knowledge::{Kind, Revision, item_uk, revision_uk};

use crate::config::BridgeConfig;
use crate::error::{ErrorKind, StorageError, from_sdk};
use crate::queries::{self, Query};

/// The labels an image may contain: the eight kind labels of `Kind::IMAGE` (`:ModelRoute`
/// never), the revision label and the item label (spec-mãe §4.3, spec S2a §4.6, closed
/// allowlist).
pub const IMAGE_ALLOWED_LABELS: [&str; 10] = [
    "AgentPersona",
    "AgentHeartbeat",
    "AgentTool",
    "SubagentProfile",
    "Skill",
    "Command",
    "AgentTraining",
    "ModelProfile",
    "KnowledgeRevision",
    "KnowledgeItem",
];

/// Items per page when reading active revisions (SPEC §10.4.2).
const IMAGE_PAGE_ROWS: i64 = 1_024;

/// What an image database holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageDbContent {
    /// Distinct labels present, sorted. Truncated after
    /// `IMAGE_ALLOWED_LABELS.len() + 1` entries, which always includes a
    /// label outside the allowlist when there is one.
    pub labels: Vec<String>,
    /// Active revisions, ordered by item `uk`. Empty, without reading any
    /// item, when `labels` has a label outside `IMAGE_ALLOWED_LABELS`.
    pub items: Vec<Revision>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageDbMode {
    /// New database (`--create=true --durability sync`).
    Create,
    /// Existing database opened for writing (harness only).
    #[cfg_attr(not(feature = "harness"), allow(dead_code))]
    Write,
    /// Existing database opened `--read-only`.
    ReadOnly,
}

impl ImageDbMode {
    fn bridge_args(self) -> &'static [&'static str] {
        match self {
            Self::Create => &["--create=true", "--durability", "sync"],
            Self::Write => &["--create=false", "--durability", "sync"],
            Self::ReadOnly => &["--create=false", "--read-only"],
        }
    }
}

/// Creates the image database at `db` (absolute, must not exist) and writes,
/// for every revision, its `:KnowledgeItem`, the revision node (kind label +
/// `:KnowledgeRevision`), ACTIVE and REVISION_OF, in one durable write
/// transaction. No REFERS_TO edge is written (desenho 03b §7).
pub async fn write_image_db(
    bridge: &BridgeConfig,
    db: &Path,
    items: &[Revision],
) -> Result<(), StorageError> {
    check_unique_keys(items)?;
    let mut connection = open_image_db(bridge, db, ImageDbMode::Create).await?;
    let written = write_items(&mut connection, items).await;
    let closed = close(connection).await;
    written?;
    closed
}

/// Opens the image database read-only and returns its labels and active
/// revisions. The labels come first: with one outside `IMAGE_ALLOWED_LABELS`
/// the items are left empty and not decoded.
pub async fn read_image_db(
    bridge: &BridgeConfig,
    db: &Path,
) -> Result<ImageDbContent, StorageError> {
    read_image_db_paged(bridge, db, IMAGE_PAGE_ROWS).await
}

/// Opens the image database read-only, exports it with the SDK `export` to
/// `ltx1` (absolute, must not exist; the caller removes it) and returns the
/// `logical_digest` of the report (desenho 03b §7). The digest covers the
/// graph and leaves out commit ids, the database UUID and the physical layout,
/// so a `tacdb backup` + `tacdb restore` keeps it.
pub async fn image_db_logical_digest(
    bridge: &BridgeConfig,
    db: &Path,
    ltx1: &Path,
) -> Result<String, StorageError> {
    let mut connection = open_image_db(bridge, db, ImageDbMode::ReadOnly).await?;
    let exported = connection
        .export(ltx1, ExportOptions::default())
        .await
        .map_err(|error| from_sdk("export image database", error));
    let closed = close(connection).await;
    let report = exported?;
    closed?;
    Ok(report.logical_digest)
}

async fn read_image_db_paged(
    bridge: &BridgeConfig,
    db: &Path,
    page_rows: i64,
) -> Result<ImageDbContent, StorageError> {
    let mut connection = open_image_db(bridge, db, ImageDbMode::ReadOnly).await?;
    let read = read_content(&mut connection, page_rows).await;
    let closed = close(connection).await;
    let content = read?;
    closed?;
    Ok(content)
}

pub(crate) async fn open_image_db(
    bridge: &BridgeConfig,
    db: &Path,
    mode: ImageDbMode,
) -> Result<Connection, StorageError> {
    if !db.is_absolute() {
        return Err(validation(format!(
            "image database path must be absolute: {}",
            db.display()
        )));
    }
    let exists = tokio::fs::try_exists(db)
        .await
        .map_err(|error| io_error("stat image database", &error))?;
    match (mode, exists) {
        (ImageDbMode::Create, true) => {
            return Err(validation(format!(
                "image database already exists: {}",
                db.display()
            )));
        }
        (ImageDbMode::Write | ImageDbMode::ReadOnly, false) => {
            return Err(StorageError {
                kind: ErrorKind::NotFound,
                code: None,
                message: format!("image database not found: {}", db.display()),
                commit_token: None,
            });
        }
        _ => {}
    }
    let sha256 = Sha256::from_hex(&bridge.sha256_hex).map_err(|error| StorageError {
        kind: ErrorKind::Unavailable,
        code: Some("bridge_checksum".to_owned()),
        message: error.to_string(),
        commit_token: None,
    })?;
    let mut launch = LaunchOptions::new(db, &bridge.binary, sha256);
    launch.bridge_args = mode.bridge_args().iter().map(Into::into).collect();
    Connection::open(ConnectionOptions::data_pilot(launch))
        .await
        .map_err(|error| from_sdk("open image database", error))
}

pub(crate) async fn close(connection: Connection) -> Result<(), StorageError> {
    connection
        .close()
        .await
        .map_err(|error| from_sdk("close image database", error))
}

fn check_unique_keys(items: &[Revision]) -> Result<(), StorageError> {
    let mut seen = BTreeSet::new();
    for item in items {
        if !seen.insert((item.kind, item.key.as_str())) {
            return Err(validation(format!(
                "duplicate image item {}/{}",
                item.kind.as_str(),
                item.key
            )));
        }
    }
    Ok(())
}

fn create_revision_query(kind: Kind) -> &'static Query {
    match kind {
        Kind::Persona => &queries::IMAGE_CREATE_REVISION_PERSONA,
        Kind::Heartbeat => &queries::IMAGE_CREATE_REVISION_HEARTBEAT,
        Kind::Tool => &queries::IMAGE_CREATE_REVISION_TOOL,
        Kind::Subagent => &queries::IMAGE_CREATE_REVISION_SUBAGENT,
        Kind::Skill => &queries::IMAGE_CREATE_REVISION_SKILL,
        Kind::Command => &queries::IMAGE_CREATE_REVISION_COMMAND,
        Kind::Training => &queries::IMAGE_CREATE_REVISION_TRAINING,
        Kind::Model => &queries::IMAGE_CREATE_REVISION_MODEL,
        // Never in a real image: load refuses the label (allowlist). Tests build hostile images.
        Kind::Route => &queries::IMAGE_CREATE_REVISION_ROUTE,
    }
}

pub(crate) async fn write_items(
    connection: &mut Connection,
    items: &[Revision],
) -> Result<(), StorageError> {
    let mut tx = connection
        .begin_write()
        .await
        .map_err(|error| from_sdk("begin image write", error))?;
    for item in items {
        // One statement per item: item, revision, ACTIVE and REVISION_OF.
        // `content` goes in fragments: escaped JSON of a 192 KiB text can
        // exceed the 256 KiB frame (SPEC §10.4.2).
        let query = create_revision_query(item.kind);
        let created = tx
            .exec_with_fragmented_params(query.text, &revision_params(item)?, &["content"])
            .await
            .map_err(|error| from_sdk("create image item", error))?;
        expect_one_row(created.rows.len(), "create image item")?;
    }
    let receipt = tx
        .commit()
        .await
        .map_err(|error| from_sdk("commit image write", error))?;
    if !receipt.durable {
        return Err(StorageError {
            kind: ErrorKind::Uncertain,
            code: None,
            message: "image write committed without durability".to_owned(),
            commit_token: Some(*receipt.token.as_bytes()),
        });
    }
    Ok(())
}

fn revision_params(item: &Revision) -> Result<DataParams, StorageError> {
    Ok(DataParams::from([
        (
            "item_uk".to_owned(),
            DataValue::String(item_uk(&item.agent, item.kind, &item.key)),
        ),
        (
            "uk".to_owned(),
            DataValue::String(revision_uk(
                &item.agent,
                item.kind,
                &item.key,
                item.revision,
            )),
        ),
        (
            "agent".to_owned(),
            DataValue::String(item.agent.as_str().to_owned()),
        ),
        (
            "kind".to_owned(),
            DataValue::String(item.kind.as_str().to_owned()),
        ),
        ("key".to_owned(), DataValue::String(item.key.clone())),
        ("revision".to_owned(), int(item.revision, "revision")?),
        (
            "content".to_owned(),
            DataValue::String(item.content.clone()),
        ),
        ("meta".to_owned(), DataValue::String(item.meta_jcs.clone())),
        ("bytes".to_owned(), int(item.bytes, "bytes")?),
        ("sha256".to_owned(), DataValue::String(item.sha256.clone())),
        ("origin".to_owned(), DataValue::String(item.origin.clone())),
        ("created_at".to_owned(), DataValue::Int(item.created_at_ms)),
    ]))
}

fn int(value: u64, field: &str) -> Result<DataValue, StorageError> {
    i64::try_from(value)
        .map(DataValue::Int)
        .map_err(|_| validation(format!("{field} does not fit a signed 64-bit integer")))
}

fn expect_one_row(rows: usize, context: &str) -> Result<(), StorageError> {
    if rows == 1 {
        Ok(())
    } else {
        Err(StorageError {
            kind: ErrorKind::Data,
            code: None,
            message: format!("{context}: expected 1 row, got {rows}"),
            commit_token: None,
        })
    }
}

async fn read_content(
    connection: &mut Connection,
    page_rows: i64,
) -> Result<ImageDbContent, StorageError> {
    let mut tx = connection
        .begin_read()
        .await
        .map_err(|error| from_sdk("begin image read", error))?;
    let labels = read_labels(&mut tx).await?;
    // Closed allowlist first (spec-mãe §4.3): with a label outside it, no item
    // is decoded, so the caller reports `unsupported_label` and not whatever
    // the forbidden label breaks in an item.
    let allowed = labels
        .iter()
        .all(|label| IMAGE_ALLOWED_LABELS.contains(&label.as_str()));
    let items = if allowed {
        let items = read_items(&mut tx, page_rows).await?;
        let count = count_items(&mut tx).await?;
        if count != items.len() as u64 {
            return Err(invalid_image(format!(
                "image has {count} items but {} were read: an item uk appears more than once \
                 or is missing, empty or not a string",
                items.len()
            )));
        }
        items
    } else {
        Vec::new()
    };
    tx.rollback()
        .await
        .map_err(|error| from_sdk("end image read", error))?;
    Ok(ImageDbContent { labels, items })
}

async fn read_labels(tx: &mut Transaction<'_>) -> Result<Vec<String>, StorageError> {
    let limit = i64::try_from(IMAGE_ALLOWED_LABELS.len() + 1).expect("small constant");
    let params = DataParams::from([("limit".to_owned(), DataValue::Int(limit))]);
    let result = tx
        .query(queries::IMAGE_DISTINCT_LABELS.text, &params)
        .await
        .map_err(|error| from_sdk("list image labels", error))?;
    result
        .rows
        .into_iter()
        .map(|row| match <[DataValue; 1]>::try_from(row) {
            Ok([DataValue::String(label)]) => Ok(label),
            _ => Err(invalid_image("label row is not a single string")),
        })
        .collect()
}

async fn count_items(tx: &mut Transaction<'_>) -> Result<u64, StorageError> {
    let result = tx
        .query(queries::IMAGE_ITEM_COUNT.text, &DataParams::new())
        .await
        .map_err(|error| from_sdk("count image items", error))?;
    match <[Vec<DataValue>; 1]>::try_from(result.rows) {
        Ok([row]) => match <[DataValue; 1]>::try_from(row) {
            Ok([count]) => unsigned(count, "item count"),
            Err(_) => Err(invalid_image("item count row is not a single value")),
        },
        Err(_) => Err(invalid_image("item count is not a single row")),
    }
}

/// Reads the items page by page. Every item read has a non-empty string
/// `uk`; `read_content` compares their number with `IMAGE_ITEM_COUNT`.
async fn read_items(
    tx: &mut Transaction<'_>,
    page_rows: i64,
) -> Result<Vec<Revision>, StorageError> {
    let mut items = Vec::new();
    let mut after = String::new();
    loop {
        let params = DataParams::from([
            ("after".to_owned(), DataValue::String(after.clone())),
            ("limit".to_owned(), DataValue::Int(page_rows)),
        ]);
        let mut stream = tx
            .query_stream_with_fragments(queries::IMAGE_ACTIVE_PAGE.text, &params)
            .await
            .map_err(|error| from_sdk("read image revisions", error))?;
        let mut last: Option<String> = None;
        while let Some(row) = stream
            .next_row()
            .await
            .map_err(|error| from_sdk("read image revisions", error))?
        {
            let (uk, revision) = decode_item_row(row)?;
            if last.as_deref() == Some(uk.as_str()) {
                return Err(invalid_image(format!(
                    "item {uk:?} appears more than once (two item nodes or two ACTIVE edges)"
                )));
            }
            last = Some(uk);
            items.push(revision);
        }
        let stats = stream
            .finish()
            .await
            .map_err(|error| from_sdk("read image revisions", error))?;
        if !stats.complete {
            return Err(invalid_image("incomplete read of image revisions"));
        }
        match last {
            Some(uk) => after = uk,
            None => return Ok(items),
        }
    }
}

fn decode_item_row(row: Vec<DataValue>) -> Result<(String, Revision), StorageError> {
    let [
        uk,
        active_revision,
        active_sha256,
        labels,
        revision_item_uk,
        agent,
        kind,
        key,
        revision,
        content,
        meta,
        bytes,
        sha256,
        origin,
        created_at,
    ] = <[DataValue; 15]>::try_from(row)
        .map_err(|_| invalid_image("item row has the wrong number of columns"))?;
    let uk = text(uk, "uk")?;
    let labels = match labels {
        DataValue::Null => {
            return Err(invalid_image(format!("item {uk:?} has no active revision")));
        }
        DataValue::List(values) => values
            .into_iter()
            .map(|value| text(value, "label"))
            .collect::<Result<BTreeSet<_>, _>>()?,
        _ => return Err(invalid_image("labels is not a list")),
    };
    let agent =
        AgentId::parse(&text(agent, "agent")?).map_err(|error| invalid_image(error.to_string()))?;
    let kind =
        Kind::parse(&text(kind, "kind")?).map_err(|error| invalid_image(error.to_string()))?;
    let expected_labels = BTreeSet::from([kind.label().to_owned(), "KnowledgeRevision".to_owned()]);
    if labels != expected_labels {
        return Err(invalid_image(format!(
            "item {uk:?}: labels {labels:?} do not match kind {}",
            kind.as_str()
        )));
    }
    let key = text(key, "key")?;
    if uk != item_uk(&agent, kind, &key) || text(revision_item_uk, "item_uk")? != uk {
        return Err(invalid_image(format!(
            "item {uk:?} does not match its active revision"
        )));
    }
    let revision = unsigned(revision, "revision")?;
    let sha256 = text(sha256, "sha256")?;
    if unsigned(active_revision, "active_revision")? != revision
        || text(active_sha256, "active_sha256")? != sha256
    {
        return Err(invalid_image(format!(
            "item {uk:?}: active_revision or active_sha256 differs from the revision"
        )));
    }
    let revision = Revision {
        agent,
        kind,
        key,
        revision,
        content: text(content, "content")?,
        meta_jcs: text(meta, "meta")?,
        bytes: unsigned(bytes, "bytes")?,
        sha256,
        origin: text(origin, "origin")?,
        created_at_ms: signed(created_at, "created_at")?,
    };
    Ok((uk, revision))
}

fn text(value: DataValue, field: &str) -> Result<String, StorageError> {
    match value {
        DataValue::String(text) => Ok(text),
        DataValue::Null => Err(invalid_image(format!("{field} is missing"))),
        _ => Err(invalid_image(format!("{field} is not a string"))),
    }
}

fn signed(value: DataValue, field: &str) -> Result<i64, StorageError> {
    match value {
        DataValue::Int(number) => Ok(number),
        DataValue::Null => Err(invalid_image(format!("{field} is missing"))),
        _ => Err(invalid_image(format!("{field} is not an integer"))),
    }
}

fn unsigned(value: DataValue, field: &str) -> Result<u64, StorageError> {
    u64::try_from(signed(value, field)?).map_err(|_| invalid_image(format!("{field} is negative")))
}

fn validation(message: String) -> StorageError {
    StorageError {
        kind: ErrorKind::Validation,
        code: None,
        message,
        commit_token: None,
    }
}

/// A well-formed database whose content is not a valid image.
fn invalid_image(message: impl Into<String>) -> StorageError {
    StorageError {
        kind: ErrorKind::Validation,
        code: Some("image_invalid".to_owned()),
        message: message.into(),
        commit_token: None,
    }
}

fn io_error(context: &str, error: &std::io::Error) -> StorageError {
    StorageError {
        kind: ErrorKind::Io,
        code: None,
        message: format!("{context}: {error}"),
        commit_token: None,
    }
}
