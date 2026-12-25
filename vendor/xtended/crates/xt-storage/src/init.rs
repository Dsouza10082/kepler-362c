//! `agent init` (SPEC §10.3.1, spec-mãe §11.1 item 3 and §11.4), daemon stopped.
//! The only code that creates the agent's databases (`--create=true`).

use std::path::Path;

use xt_domain::ids::AgentId;

use crate::actor::{
    self, begin_read, begin_write, end_read, expect_one, finish, now_ms, params, rows, text,
};
use crate::cli::{self, IndexCreate};
use crate::config::BridgeConfig;
use crate::error::{ErrorKind, StorageError};
use crate::indexes::{self, PROPERTY_INDEXES};
use crate::paths::AgentPaths;
use crate::probe::{self, Capabilities, Capability};
use crate::queries;
use crate::schema::{self, Role};

#[derive(Debug, Clone)]
pub struct InitReport {
    pub paths: AgentPaths,
    pub property_index: Capability,
    pub fts_indexes: Vec<String>,
    pub property_indexes: Vec<String>,
}

fn db_path(paths: &AgentPaths, role: Role) -> &Path {
    match role {
        Role::Knowledge => &paths.knowledge,
        Role::Sessions => &paths.sessions,
    }
}

fn check_paths(paths: &AgentPaths, agent: &AgentId) -> Result<(), StorageError> {
    if paths != &AgentPaths::new(&paths.data_root, agent) {
        return Err(StorageError::new(
            ErrorKind::Validation,
            format!("paths do not belong to agent {}", agent.as_str()),
        ));
    }
    if !paths.data_root.is_absolute() {
        return Err(StorageError::new(
            ErrorKind::Validation,
            format!("data root must be absolute: {}", paths.data_root.display()),
        ));
    }
    Ok(())
}

/// Whether `provision` runs the property-index probe and creates the property indexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PropertyIndexes {
    /// Probe and, when `supported`, create every property index (production).
    Probe,
    /// No probe and no property index; `property_index: unsupported` is stored
    /// (the `unsupported` path of spec-mãe §11.4, test harness only).
    #[cfg_attr(not(feature = "harness"), allow(dead_code))]
    Skip,
}

/// mkdir 0700 (fails if <root>/<id>/ exists), creates both DBs with :TacSchema, FTS indexes,
/// property-index probe, stores capabilities. Does NOT run check --full (caller does, after optional image import).
pub async fn init_agent(
    bridge: &BridgeConfig,
    paths: &AgentPaths,
    agent: &AgentId,
) -> Result<InitReport, StorageError> {
    init_agent_with(bridge, paths, agent, PropertyIndexes::Probe).await
}

/// `init_agent` with the property indexes chosen by `mode`.
pub(crate) async fn init_agent_with(
    bridge: &BridgeConfig,
    paths: &AgentPaths,
    agent: &AgentId,
    mode: PropertyIndexes,
) -> Result<InitReport, StorageError> {
    check_paths(paths, agent)?;
    cli::verify_bridge(bridge).await?;
    xt_platform::create_private_dir(&paths.dir).map_err(|error| {
        let (kind, code) = if error.kind() == std::io::ErrorKind::AlreadyExists {
            (ErrorKind::Validation, "agent_exists")
        } else {
            (ErrorKind::Io, "io")
        };
        StorageError::with_code(kind, code, format!("{}: {error}", paths.dir.display()))
    })?;
    let created = async {
        xt_platform::restrict_dir(&paths.dir).map_err(|error| {
            StorageError::new(
                ErrorKind::Io,
                format!("chmod {}: {error}", paths.dir.display()),
            )
        })?;
        for role in Role::BOTH {
            create_database(bridge, db_path(paths, role), role, agent).await?;
        }
        provision(bridge, paths, mode).await
    }
    .await;
    if created.is_err() {
        // Only this call created the directory: leave nothing half made.
        let _ = std::fs::remove_dir_all(&paths.dir);
    }
    created
}

/// Re-runs the probe and creates missing indexes on an existing agent (daemon stopped).
pub async fn upgrade_indexes(
    bridge: &BridgeConfig,
    paths: &AgentPaths,
    agent: &AgentId,
) -> Result<InitReport, StorageError> {
    check_paths(paths, agent)?;
    cli::verify_bridge(bridge).await?;
    for role in Role::BOTH {
        let path = db_path(paths, role);
        let mut conn = actor::connect(bridge, path, false).await?;
        let checked = async {
            let mut tx = begin_read(&mut conn).await?;
            let record = schema::read(&mut tx).await;
            end_read(tx).await;
            let record = record?.ok_or_else(|| {
                StorageError::new(
                    ErrorKind::Validation,
                    format!("{} has no :TacSchema", path.display()),
                )
            })?;
            record.check(role, agent).map_err(|problem| {
                StorageError::new(
                    ErrorKind::Validation,
                    format!("{}: {problem:?}", path.display()),
                )
            })?;
            let previous = record
                .capabilities
                .as_deref()
                .map(Capabilities::from_json)
                .transpose()?;
            tracing::info!(role = role.as_str(), ?previous, "upgrading indexes");
            Ok(())
        }
        .await;
        let closed = conn.close().await;
        checked?;
        closed.map_err(|error| crate::error::from_sdk("close", error))?;
    }
    provision(bridge, paths, PropertyIndexes::Probe).await
}

async fn create_database(
    bridge: &BridgeConfig,
    path: &Path,
    role: Role,
    agent: &AgentId,
) -> Result<(), StorageError> {
    let mut conn = actor::connect(bridge, path, true).await?;
    let written = async {
        let mut tx = begin_write(&mut conn).await?;
        let placeholder = Capabilities {
            property_index: Capability::Unsupported,
            label_predicate: Capability::Unsupported,
            min_match: Capability::Unsupported,
        };
        let created = rows(
            &mut tx,
            &queries::SCHEMA_CREATE,
            &schema::schema_params(role, agent, now_ms(), &bridge.tacdb_build(), &placeholder),
        )
        .await;
        let created = created.and_then(|found| expect_one(found.len(), &queries::SCHEMA_CREATE));
        finish(tx, created, "create :TacSchema").await.map(|_| ())
    }
    .await;
    let closed = conn
        .close()
        .await
        .map_err(|error| crate::error::from_sdk("close", error));
    written.and(closed)
}

/// Probe, indexes and capabilities on two existing databases (idempotent).
/// With `PropertyIndexes::Skip` neither the probe nor any property index runs.
async fn provision(
    bridge: &BridgeConfig,
    paths: &AgentPaths,
    mode: PropertyIndexes,
) -> Result<InitReport, StorageError> {
    let probe = &PROPERTY_INDEXES[0];
    let property_index = match mode {
        PropertyIndexes::Skip => Capability::Unsupported,
        PropertyIndexes::Probe => {
            match cli::index_create(bridge, &paths.knowledge, &probe.declaration()).await? {
                IndexCreate::Online => Capability::Supported,
                IndexCreate::DeclarationRefused(reason) => {
                    tracing::info!(%reason, "property indexes unsupported by this tacdb build");
                    Capability::Unsupported
                }
            }
        }
    };
    let mut property_indexes = Vec::new();
    if property_index.is_supported() {
        property_indexes.push(probe.name.to_owned());
        for index in &PROPERTY_INDEXES[1..] {
            match cli::index_create(bridge, db_path(paths, index.role), &index.declaration())
                .await?
            {
                IndexCreate::Online => property_indexes.push(index.name.to_owned()),
                IndexCreate::DeclarationRefused(reason) => {
                    return Err(StorageError::with_code(
                        ErrorKind::Index,
                        "index_not_online",
                        reason,
                    ));
                }
            }
        }
    }
    let mut fts_indexes = Vec::new();
    for index in &indexes::FTS_INDEXES {
        match cli::index_create(bridge, db_path(paths, index.role), &index.declaration()).await? {
            IndexCreate::Online => fts_indexes.push(index.name.to_owned()),
            IndexCreate::DeclarationRefused(reason) => {
                return Err(StorageError::with_code(
                    ErrorKind::Index,
                    "index_not_online",
                    reason,
                ));
            }
        }
    }
    let mut conn = actor::connect(bridge, &paths.knowledge, false).await?;
    let probed = async {
        let mut tx = begin_read(&mut conn).await?;
        let label_predicate = probe::label_predicate(&mut tx).await;
        let min_match = probe::min_match(&mut tx).await;
        end_read(tx).await;
        Ok::<_, StorageError>((label_predicate?, min_match?))
    }
    .await;
    let closed = conn
        .close()
        .await
        .map_err(|error| crate::error::from_sdk("close", error));
    let (label_predicate, min_match) = probed?;
    closed?;
    let capabilities = Capabilities {
        property_index,
        label_predicate,
        min_match,
    };
    for role in Role::BOTH {
        store_capabilities(bridge, db_path(paths, role), &capabilities).await?;
    }
    Ok(InitReport {
        paths: paths.clone(),
        property_index,
        fts_indexes,
        property_indexes,
    })
}

async fn store_capabilities(
    bridge: &BridgeConfig,
    path: &Path,
    capabilities: &Capabilities,
) -> Result<(), StorageError> {
    let mut conn = actor::connect(bridge, path, false).await?;
    let written = async {
        let mut tx = begin_write(&mut conn).await?;
        let set = rows(
            &mut tx,
            &queries::SCHEMA_SET_CAPABILITIES,
            &params([("capabilities", text(capabilities.to_json()))]),
        )
        .await
        .and_then(|found| expect_one(found.len(), &queries::SCHEMA_SET_CAPABILITIES));
        finish(tx, set, "store capabilities").await.map(|_| ())
    }
    .await;
    let closed = conn
        .close()
        .await
        .map_err(|error| crate::error::from_sdk("close", error));
    written.and(closed)
}
