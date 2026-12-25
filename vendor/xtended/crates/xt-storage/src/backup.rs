//! Backup and restore of the pair (SPEC §10.8.3, spec-mãe §11.1 item 12).

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tacdb::{CheckLevel, CheckOptions};
use xt_domain::ids::AgentId;

use crate::actor::{self, ActorHandle, Lane, begin_read, end_read};
use crate::cli;
use crate::config::{BridgeConfig, is_sha256_hex};
use crate::error::{ErrorKind, StorageError, from_sdk};
use crate::open::Storage;
use crate::paths::AgentPaths;
use crate::schema::{self, Role, SCHEMA_VERSION};

pub const PAIR_MANIFEST_FILE: &str = "pair-manifest.json";
pub const SESSIONS_IMAGE_FILE: &str = "sessions.img";
pub const KNOWLEDGE_IMAGE_FILE: &str = "knowledge.img";
/// Created with `O_EXCL` in `out_dir` while a pair backup writes there: it
/// makes the call the only owner of `out_dir`, and is removed at the end.
const BACKUP_MARKER: &str = ".xt-backup-in-progress";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairImage {
    pub file: String,
    pub commit_id: u64,
    pub sha256: String,
    pub image_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairManifest {
    pub agent_id: String,
    pub schema_version: u32,
    pub bridge_sha256: String,
    pub tacdb_build: String,
    pub sessions: PairImage,
    pub knowledge: PairImage,
    pub created_at: String,
}

fn io(context: impl std::fmt::Display, error: std::io::Error) -> StorageError {
    StorageError::new(ErrorKind::Io, format!("{context}: {error}"))
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::new(ErrorKind::Validation, message)
}

/// sha256 hex and size of a file, read in chunks.
fn hash_file(path: &Path) -> Result<(String, u64), StorageError> {
    let mut file = File::open(path).map_err(|error| io(path.display(), error))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| io(path.display(), error))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

/// RFC 3339 UTC with second precision, without a date crate.
pub(crate) fn rfc3339_utc(unix_seconds: i64) -> String {
    let days = unix_seconds.div_euclid(86_400);
    let seconds = unix_seconds.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds / 3_600,
        seconds % 3_600 / 60,
        seconds % 60
    )
}

fn image(
    summary: &tacdb::BackupSummary,
    path: &Path,
    file: &str,
) -> Result<PairImage, StorageError> {
    let (sha256, image_bytes) = hash_file(path)?;
    if image_bytes != summary.image_bytes {
        return Err(StorageError::new(
            ErrorKind::Data,
            format!(
                "{file}: {image_bytes} bytes on disk, bridge reported {}",
                summary.image_bytes
            ),
        ));
    }
    Ok(PairImage {
        file: file.to_owned(),
        commit_id: summary.commit_id,
        sha256,
        image_bytes,
    })
}

/// `check(Full)` through the actor that owns the bridge (SPEC §10.8.3).
async fn check_online(actor: &ActorHandle) -> Result<(), StorageError> {
    actor
        .call(Lane::Low, move |cx| {
            Box::pin(async move {
                let (conn, _) = cx.parts()?;
                let report = conn
                    .check(CheckLevel::Full, CheckOptions::default())
                    .await
                    .map_err(|error| from_sdk("check full", error))?;
                if report.ok {
                    Ok(())
                } else {
                    Err(StorageError::with_code(
                        ErrorKind::Data,
                        "check_problems",
                        format!("online check found problems: {:?}", report.problems),
                    ))
                }
            })
        })
        .await
}

/// The tacdb sidecar published beside `image`.
fn sidecar_name(image: &str) -> String {
    format!("{image}.manifest.json")
}

/// The names a pair backup publishes in `out_dir`: both images, their
/// sidecars and the pair manifest.
fn published_names() -> [String; 5] {
    [
        SESSIONS_IMAGE_FILE.to_owned(),
        sidecar_name(SESSIONS_IMAGE_FILE),
        KNOWLEDGE_IMAGE_FILE.to_owned(),
        sidecar_name(KNOWLEDGE_IMAGE_FILE),
        PAIR_MANIFEST_FILE.to_owned(),
    ]
}

/// True for what a pair backup may leave in `out_dir`: a published name, the
/// `.lock` the bridge keeps beside it, or the `<name>.tmp-<hex>` temporary the
/// bridge writes before publishing it (removed only by the bridge's own
/// cleanup, which a SIGKILL skips).
fn is_backup_output(name: &str) -> bool {
    published_names().iter().any(|published| {
        name.strip_prefix(published.as_str())
            .is_some_and(|rest| rest.is_empty() || rest == ".lock" || rest.starts_with(".tmp-"))
    })
}

/// Online: check(Full) + backup of sessions, then knowledge, into the absolute, existing, empty `out_dir`;
/// writes sessions.img, knowledge.img (with their .manifest.json sidecars) and pair-manifest.json.
/// `agent` must be the agent `storage` was opened for. The call first reserves
/// `out_dir` by creating `.xt-backup-in-progress` with `O_EXCL`: a second call
/// on the same `out_dir` meanwhile is refused (`Validation`) without touching
/// anything. On any error after the reservation, what this call wrote
/// (bridge temporaries included) is removed, so `out_dir` is empty again; the
/// reservation is removed at the end, with success or failure.
pub async fn backup_pair(
    storage: &Storage,
    agent: &AgentId,
    bridge: &BridgeConfig,
    out_dir: &Path,
) -> Result<PairManifest, StorageError> {
    if agent != storage.knowledge.agent() {
        return Err(invalid(format!(
            "backup for agent {:?} of storage opened for {:?}",
            agent.as_str(),
            storage.knowledge.agent().as_str()
        )));
    }
    if !out_dir.is_absolute() {
        return Err(invalid(format!(
            "out_dir must be absolute: {}",
            out_dir.display()
        )));
    }
    let marker = out_dir.join(BACKUP_MARKER);
    xt_platform::private_file(OpenOptions::new().write(true).create_new(true))
        .open(&marker)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => invalid(format!(
                "out_dir is in use by another backup: {}",
                out_dir.display()
            )),
            _ => io(marker.display(), error),
        })?;
    // Checked after the reservation, so that a backup finished meanwhile is
    // seen. Nothing is cleaned when out_dir is not empty: its files are not ours.
    let empty = only_the_marker(out_dir).and_then(|empty| {
        if empty {
            Ok(())
        } else {
            Err(invalid(format!(
                "out_dir must be empty: {}",
                out_dir.display()
            )))
        }
    });
    if let Err(error) = empty {
        release(out_dir);
        return Err(error);
    }
    let written = write_pair(storage, agent, bridge, out_dir).await;
    // The reservation is held until the pair is durable or cleaned, so that no
    // other call can take out_dir while this one may still remove files from it.
    let written = written.and_then(|manifest| {
        xt_platform::sync_dir(out_dir).map_err(|error| io(out_dir.display(), error))?;
        Ok(manifest)
    });
    if written.is_err() {
        // out_dir was empty and reserved: every one of these names is this call's.
        remove_outputs(out_dir);
    }
    release(out_dir);
    written
}

/// True when `out_dir` holds nothing but this call's reservation.
fn only_the_marker(out_dir: &Path) -> Result<bool, StorageError> {
    for entry in std::fs::read_dir(out_dir).map_err(|error| io(out_dir.display(), error))? {
        let entry = entry.map_err(|error| io(out_dir.display(), error))?;
        if entry.file_name() != BACKUP_MARKER {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Removes this call's reservation of `out_dir`.
fn release(out_dir: &Path) {
    let marker = out_dir.join(BACKUP_MARKER);
    if let Err(error) = std::fs::remove_file(&marker)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %marker.display(), %error, "backup reservation left behind");
    }
}

/// Removes what a failed pair backup left in `out_dir` (see `is_backup_output`).
fn remove_outputs(out_dir: &Path) {
    let entries = match std::fs::read_dir(out_dir) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(path = %out_dir.display(), %error, "partial backup not cleaned");
            return;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_str().is_some_and(is_backup_output) {
            continue;
        }
        let path = entry.path();
        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), %error, "partial backup file left behind");
        }
    }
}

async fn write_pair(
    storage: &Storage,
    agent: &AgentId,
    bridge: &BridgeConfig,
    out_dir: &Path,
) -> Result<PairManifest, StorageError> {
    let sessions_path = out_dir.join(SESSIONS_IMAGE_FILE);
    let knowledge_path = out_dir.join(KNOWLEDGE_IMAGE_FILE);
    // SPEC §10.8.3: sessions first, so every outbox entry applied in it is in the knowledge image.
    check_online(storage.sessions.actor()).await?;
    let sessions = storage.sessions.backup(&sessions_path).await?;
    check_online(storage.knowledge.actor()).await?;
    let knowledge = storage.knowledge.backup(&knowledge_path).await?;
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default();
    let manifest = PairManifest {
        agent_id: agent.as_str().to_owned(),
        schema_version: SCHEMA_VERSION,
        bridge_sha256: bridge.sha256_hex.clone(),
        tacdb_build: bridge.tacdb_build(),
        sessions: image(&sessions, &sessions_path, SESSIONS_IMAGE_FILE)?,
        knowledge: image(&knowledge, &knowledge_path, KNOWLEDGE_IMAGE_FILE)?,
        created_at: rfc3339_utc(created),
    };
    let path = out_dir.join(PAIR_MANIFEST_FILE);
    let json = serde_json::to_vec_pretty(&manifest).expect("manifest serializes");
    std::fs::write(&path, json).map_err(|error| io(path.display(), error))?;
    xt_platform::sync_file(&path).map_err(|error| io(path.display(), error))?;
    Ok(manifest)
}

fn read_manifest(from_dir: &Path) -> Result<PairManifest, StorageError> {
    let path = from_dir.join(PAIR_MANIFEST_FILE);
    let text = std::fs::read_to_string(&path).map_err(|error| io(path.display(), error))?;
    let manifest: PairManifest = serde_json::from_str(&text)
        .map_err(|error| invalid(format!("{}: {error}", path.display())))?;
    if manifest.schema_version != SCHEMA_VERSION {
        return Err(invalid(format!(
            "pair schema version {} differs from {SCHEMA_VERSION}",
            manifest.schema_version
        )));
    }
    for image in [&manifest.sessions, &manifest.knowledge] {
        if !is_sha256_hex(&image.sha256) {
            return Err(invalid(format!("{}: malformed sha256", image.file)));
        }
    }
    if manifest.sessions.file != SESSIONS_IMAGE_FILE
        || manifest.knowledge.file != KNOWLEDGE_IMAGE_FILE
    {
        return Err(invalid("pair manifest names unexpected image files"));
    }
    Ok(manifest)
}

fn integrity(message: String) -> StorageError {
    StorageError::with_code(ErrorKind::Validation, "image_integrity", message)
}

/// The image's commit id, sha256 and size, as the pair manifest records them,
/// must be what the tacdb sidecar beside it says (when it says it).
fn check_sidecar(from_dir: &Path, image: &PairImage) -> Result<(), StorageError> {
    let path = from_dir.join(sidecar_name(&image.file));
    let text = std::fs::read_to_string(&path).map_err(|error| io(path.display(), error))?;
    let sidecar: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| integrity(format!("{}: {error}", path.display())))?;
    // tacdb writes decimals as JSON numbers; accept a decimal string as well.
    let number = |field: &str| match &sidecar[field] {
        serde_json::Value::Number(number) => number.as_u64(),
        serde_json::Value::String(text) => text.parse().ok(),
        _ => None,
    };
    let differs = |field: &str, recorded: String, found: Option<String>| match found {
        Some(found) if found != recorded => Err(integrity(format!(
            "{}: {field} {found} differs from the pair manifest ({recorded})",
            path.display()
        ))),
        _ => Ok(()),
    };
    differs(
        "commit_id",
        image.commit_id.to_string(),
        number("commit_id").map(|n| n.to_string()),
    )?;
    differs(
        "image_bytes",
        image.image_bytes.to_string(),
        number("image_bytes").map(|n| n.to_string()),
    )?;
    differs(
        "sha256",
        image.sha256.clone(),
        sidecar["sha256"].as_str().map(str::to_owned),
    )
}

/// Opens a restored database without creating it and checks its `:TacSchema`:
/// the role of the file it was restored to and the agent of the manifest.
async fn check_restored_schema(
    bridge: &BridgeConfig,
    db: &Path,
    role: Role,
    agent: &AgentId,
) -> Result<(), StorageError> {
    let mismatch = |message: String| {
        StorageError::with_code(
            ErrorKind::Validation,
            "schema_mismatch",
            format!("{}: {message}", db.display()),
        )
    };
    let mut conn = actor::connect(bridge, db, false).await?;
    let checked = async {
        let mut tx = begin_read(&mut conn).await?;
        let record = schema::read(&mut tx).await;
        end_read(tx).await;
        match record? {
            Some(record) => record
                .check(role, agent)
                .map_err(|problem| mismatch(format!("{problem:?}"))),
            None => Err(mismatch("no :TacSchema".to_owned())),
        }
    }
    .await;
    let closed = conn
        .close()
        .await
        .map_err(|error| from_sdk(&format!("close {}", db.display()), error));
    checked.and(closed)
}

/// Offline (daemon stopped): reads pair-manifest.json, verifies both sha256 and the commit ids of the tacdb sidecars,
/// refuses when <data_root>/<agent_id>/ exists, creates it 0700, `tacdb restore` both, `check --full` both, then
/// checks each database's `:TacSchema` (role and agent of the manifest). Any failure removes the agent directory.
/// Outbox reconciliation happens at the next `open`.
pub async fn restore_pair(
    bridge: &BridgeConfig,
    from_dir: &Path,
    data_root: &Path,
) -> Result<AgentPaths, StorageError> {
    if !from_dir.is_absolute() || !data_root.is_absolute() {
        return Err(invalid("restore paths must be absolute"));
    }
    let manifest = read_manifest(from_dir)?;
    let agent = AgentId::parse(&manifest.agent_id).map_err(|error| invalid(error.to_string()))?;
    let images: Vec<(PathBuf, &PairImage)> = [&manifest.sessions, &manifest.knowledge]
        .into_iter()
        .map(|image| (from_dir.join(&image.file), image))
        .collect();
    for (path, image) in &images {
        let (sha256, bytes) = hash_file(path)?;
        if sha256 != image.sha256 || bytes != image.image_bytes {
            return Err(integrity(format!(
                "{}: sha256 {sha256} ({bytes} bytes) differs from the pair manifest",
                path.display()
            )));
        }
        check_sidecar(from_dir, image)?;
    }
    if manifest.bridge_sha256 != bridge.sha256_hex {
        tracing::warn!(
            backup = %manifest.bridge_sha256,
            current = %bridge.sha256_hex,
            "restoring a pair made by another bridge build"
        );
    }
    let paths = AgentPaths::new(data_root, &agent);
    if paths.dir.exists() {
        return Err(StorageError::with_code(
            ErrorKind::Validation,
            "agent_exists",
            format!("{} already exists", paths.dir.display()),
        ));
    }
    xt_platform::create_private_dir(&paths.dir).map_err(|error| io(paths.dir.display(), error))?;
    // From here on, any failure removes the directory this call created.
    let restored = async {
        xt_platform::restrict_dir(&paths.dir).map_err(|error| io(paths.dir.display(), error))?;
        cli::restore_image(bridge, &images[0].0, &paths.sessions).await?;
        cli::restore_image(bridge, &images[1].0, &paths.knowledge).await?;
        cli::check_full(bridge, &paths.sessions).await?;
        cli::check_full(bridge, &paths.knowledge).await?;
        check_restored_schema(bridge, &paths.sessions, Role::Sessions, &agent).await?;
        check_restored_schema(bridge, &paths.knowledge, Role::Knowledge, &agent).await
    }
    .await;
    match restored {
        Ok(()) => Ok(paths),
        Err(error) => {
            let _ = std::fs::remove_dir_all(&paths.dir);
            Err(error)
        }
    }
}
