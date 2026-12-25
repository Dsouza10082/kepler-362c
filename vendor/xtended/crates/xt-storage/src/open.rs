//! Opening by the daemon (SPEC §10.3.2): the only runtime entry point.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{Notify, watch};
use xt_domain::ids::AgentId;

use crate::actor::{self, ActorConfig, begin_read, end_read};
use crate::cli;
use crate::config::BridgeConfig;
use crate::error::StorageError;
use crate::indexes;
use crate::knowledge::KnowledgeHandle;
use crate::outbox::OutboxDriver;
use crate::paths::AgentPaths;
use crate::probe::{self, Capabilities};
use crate::schema::{self, Role, SchemaProblem};
use crate::sessions::SessionsHandle;

/// Reopen backoff after the bridge is lost (spec-mãe §9.1).
#[derive(Debug, Clone)]
pub struct ReopenPolicy {
    pub backoff_ms: Vec<u64>,
    pub unavailable_retry_ms: u64,
}

impl Default for ReopenPolicy {
    fn default() -> Self {
        Self {
            backoff_ms: vec![1_000, 2_000, 4_000, 8_000, 16_000],
            unavailable_retry_ms: 60_000,
        }
    }
}

impl ReopenPolicy {
    /// Wait before the attempt that follows `failures` failed attempts.
    pub(crate) fn delay_ms(&self, failures: usize) -> u64 {
        self.backoff_ms
            .get(failures)
            .copied()
            .unwrap_or(self.unavailable_retry_ms)
    }
}

#[derive(Debug, Clone)]
pub struct OpenOptions {
    pub agent: AgentId,
    pub paths: AgentPaths,
    pub bridge: BridgeConfig,
    pub reopen: ReopenPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Ok,
    Recovering,
    Unavailable,
}

/// Integrity of the knowledge (desenho 03b §5): `Degraded` once a required item
/// (`REQUIRED_ITEMS`) is blocked by a key conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Integrity {
    Intact,
    Degraded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StorageStatus {
    pub knowledge: Health,
    pub sessions: Health,
    /// Degraded once a `REQUIRED_ITEMS` key is blocked; never back to `Intact` while the
    /// process lives (the block is in memory).
    pub knowledge_integrity: Integrity,
}

#[derive(Debug, thiserror::Error)]
#[error("{code}: {message}")]
pub struct OpenError {
    pub code: &'static str,
    pub message: String,
}

impl OpenError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Maps a storage error met while opening to one of the documented codes.
    fn from_storage(context: &str, error: StorageError) -> Self {
        let code = match error
            .code
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("locked") => "locked",
            Some("insecure_permissions" | "unsafe_path") => "insecure_permissions",
            Some("bridge_missing") => "bridge_missing",
            Some("bridge_checksum") => "bridge_checksum",
            Some("profile") => "profile",
            Some("index_not_online") => "index_not_online",
            _ => "io",
        };
        Self::new(code, format!("{context}: {}", error.message))
    }
}

/// The two actors of an agent.
pub struct Storage {
    pub knowledge: KnowledgeHandle,
    pub sessions: SessionsHandle,
    pub capabilities: Capabilities,
    status: watch::Receiver<StorageStatus>,
    pump: tokio::task::JoinHandle<()>,
}

impl Storage {
    pub fn status(&self) -> watch::Receiver<StorageStatus> {
        self.status.clone()
    }

    /// Stops the outbox pump, then closes sessions and knowledge.
    pub async fn close(self) -> Result<(), StorageError> {
        self.pump.abort();
        let sessions = self.sessions.actor().close().await;
        let knowledge = self.knowledge.actor().close().await;
        sessions.and(knowledge)
    }
}

/// Dropping without `close` still releases both databases: the pump holds
/// clones of the two handles, so it is aborted here; once the last handle is
/// gone each actor closes its connection and its bridge exits.
impl Drop for Storage {
    fn drop(&mut self) {
        self.pump.abort();
    }
}

/// `<root>/<id>/` must be a directory with mode 0700 (SPEC §10.2.1).
fn check_dir(paths: &AgentPaths) -> Result<(), OpenError> {
    let metadata = std::fs::metadata(&paths.dir)
        .map_err(|error| OpenError::new("io", format!("{}: {error}", paths.dir.display())))?;
    if !metadata.is_dir() {
        return Err(OpenError::new(
            "io",
            format!("{} is not a directory", paths.dir.display()),
        ));
    }
    let problem = xt_platform::private_dir_problem(&paths.dir)
        .map_err(|error| OpenError::new("io", format!("{}: {error}", paths.dir.display())))?;
    if let Some(problem) = problem {
        return Err(OpenError::new(
            "insecure_permissions",
            format!("{} {problem}", paths.dir.display()),
        ));
    }
    for db in [&paths.knowledge, &paths.sessions] {
        if !db.is_file() {
            return Err(OpenError::new(
                "io",
                format!("missing database {}", db.display()),
            ));
        }
    }
    Ok(())
}

/// Index states read with the CLI before the bridge takes the lock (SPEC §10.3.2 step 5).
async fn index_states(
    bridge: &BridgeConfig,
    db: &std::path::Path,
    role: Role,
) -> Result<BTreeMap<String, String>, OpenError> {
    let context = format!("index states of {}", role.as_str());
    let mut names = cli::index_list(bridge, db)
        .await
        .map_err(|error| OpenError::from_storage(&context, error))?;
    names.extend(indexes::fts_for(role).map(|index| index.name.to_owned()));
    names.sort();
    names.dedup();
    let mut states = BTreeMap::new();
    for name in names {
        let state = cli::index_state(bridge, db, &name)
            .await
            .map_err(|error| OpenError::from_storage(&context, error))?;
        states.insert(name, state);
    }
    Ok(states)
}

fn require_online<'a>(
    states: &BTreeMap<String, String>,
    names: impl Iterator<Item = &'a str>,
) -> Result<(), OpenError> {
    for name in names {
        match states.get(name).map(String::as_str) {
            Some("online") => {}
            state => {
                return Err(OpenError::new(
                    "index_not_online",
                    format!("index {name} is {}", state.unwrap_or("missing")),
                ));
            }
        }
    }
    for (name, state) in states {
        if state == "failed" || state == "invalid" {
            return Err(OpenError::new(
                "index_not_online",
                format!("index {name} is {state}"),
            ));
        }
    }
    Ok(())
}

/// Opens one database: indexes, bridge, `:TacSchema`. Returns the stored capabilities.
async fn open_one(
    options: &OpenOptions,
    role: Role,
    ankd_synonyms_file: Option<&Path>,
) -> Result<(tacdb::Connection, Capabilities), OpenError> {
    let path = match role {
        Role::Knowledge => &options.paths.knowledge,
        Role::Sessions => &options.paths.sessions,
    };
    let states = index_states(&options.bridge, path, role).await?;
    let mut conn =
        actor::connect_with_ankd_synonyms(&options.bridge, path, false, ankd_synonyms_file)
            .await
            .map_err(|error| OpenError::from_storage(&format!("open {}", role.as_str()), error))?;
    let checked = async {
        let mut tx = begin_read(&mut conn)
            .await
            .map_err(|error| OpenError::from_storage("read schema", error))?;
        let record = schema::read(&mut tx).await;
        end_read(tx).await;
        let record = record
            .map_err(|error| OpenError::from_storage("read schema", error))?
            .ok_or_else(|| {
                OpenError::new(
                    "schema_mismatch",
                    format!("{} has no :TacSchema", path.display()),
                )
            })?;
        record
            .check(role, &options.agent)
            .map_err(|problem| match problem {
                SchemaProblem::Mismatch(message) => {
                    OpenError::new("schema_mismatch", format!("{}: {message}", path.display()))
                }
                SchemaProblem::TooNew(version) => OpenError::new(
                    "schema_too_new",
                    format!(
                        "{}: schema version {version} > {}",
                        path.display(),
                        schema::SCHEMA_VERSION
                    ),
                ),
            })?;
        let capabilities = Capabilities::from_json(record.capabilities.as_deref().unwrap_or("{}"))
            .map_err(|error| OpenError::new("schema_mismatch", error.message))?;
        require_online(&states, indexes::fts_for(role).map(|index| index.name))?;
        if capabilities.property_index.is_supported() {
            require_online(
                &states,
                indexes::properties_for(role).map(|index| index.name),
            )?;
        }
        Ok(capabilities)
    }
    .await;
    match checked {
        Ok(capabilities) => Ok((conn, capabilities)),
        Err(error) => {
            let _ = conn.close().await;
            Err(error)
        }
    }
}

/// Opens knowledge then sessions, validates, probes, then reconciles pending :KnowledgeOutbox entries,
/// then reads the required items (persona/build, training/system_prompt).
pub async fn open(options: OpenOptions) -> Result<Storage, OpenError> {
    open_with_ankd_synonyms(options, None).await
}

/// Open storage and configure optional synonym groups on the knowledge bridge.
pub async fn open_with_ankd_synonyms(
    options: OpenOptions,
    ankd_synonyms_file: Option<PathBuf>,
) -> Result<Storage, OpenError> {
    check_dir(&options.paths)?;
    cli::verify_bridge(&options.bridge)
        .await
        .map_err(|error| OpenError::from_storage("bridge", error))?;
    let (mut knowledge_conn, stored) =
        open_one(&options, Role::Knowledge, ankd_synonyms_file.as_deref()).await?;
    let probed = async {
        let mut tx = begin_read(&mut knowledge_conn).await?;
        let label_predicate = probe::label_predicate(&mut tx).await;
        let min_match = probe::min_match(&mut tx).await;
        end_read(tx).await;
        Ok::<_, StorageError>((label_predicate?, min_match?))
    }
    .await;
    let (label_predicate, min_match) = match probed {
        Ok(found) => found,
        Err(error) => {
            let _ = knowledge_conn.close().await;
            return Err(OpenError::from_storage("capability probes", error));
        }
    };
    let capabilities = Capabilities {
        property_index: stored.property_index,
        label_predicate,
        min_match,
    };
    let (sessions_conn, _) = match open_one(&options, Role::Sessions, None).await {
        Ok(opened) => opened,
        Err(error) => {
            let _ = knowledge_conn.close().await;
            return Err(error);
        }
    };
    tracing::info!(
        agent = options.agent.as_str(),
        ?capabilities,
        "storage opened"
    );

    let (status_tx, status) = watch::channel(StorageStatus {
        knowledge: Health::Ok,
        sessions: Health::Ok,
        knowledge_integrity: Integrity::Intact,
    });
    let status_tx = Arc::new(status_tx);
    let wake = Arc::new(Notify::new());
    let config = |role: Role, path: &Path, ankd_synonyms_file| ActorConfig {
        role,
        agent: options.agent.clone(),
        path: path.to_path_buf(),
        ankd_synonyms_file,
        bridge: options.bridge.clone(),
        reopen: options.reopen.clone(),
        status: status_tx.clone(),
        reopened: wake.clone(),
    };
    let knowledge = KnowledgeHandle::new(
        actor::spawn(
            knowledge_conn,
            config(
                Role::Knowledge,
                &options.paths.knowledge,
                ankd_synonyms_file,
            ),
        ),
        options.agent.clone(),
    );
    let sessions = SessionsHandle::new(
        actor::spawn(
            sessions_conn,
            config(Role::Sessions, &options.paths.sessions, None),
        ),
        wake.clone(),
    );
    let driver = OutboxDriver::new(knowledge.clone(), sessions.clone());
    let reconciled = driver.drive().await;
    let pump = tokio::spawn(async move {
        loop {
            wake.notified().await;
            match driver.drive().await {
                Ok(report) => tracing::debug!(?report, "outbox driven"),
                Err(error) => tracing::warn!(%error, "outbox drive failed"),
            }
        }
    });
    let storage = Storage {
        knowledge,
        sessions,
        capabilities,
        status,
        pump,
    };
    match reconciled {
        Ok(report) => {
            if !report.conflicts.is_empty() {
                tracing::error!(conflicts = ?report.conflicts, "outbox entries blocked at open");
            }
        }
        Err(error) => {
            let _ = storage.close().await;
            return Err(OpenError::from_storage("outbox reconciliation", error));
        }
    }
    // Decision 19: a required item in conflict is blocked (integrity degraded), not an error.
    if let Err(error) = storage.knowledge.check_required().await {
        let _ = storage.close().await;
        return Err(OpenError::from_storage("required knowledge", error));
    }
    Ok(storage)
}
