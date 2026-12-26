//! `:TacSchema` of each database (SPEC §10.2.1, §10.3.1 and §10.3.2 step 4).

use tacdb::{DataParams, DataValue, Transaction};
use xt_domain::ids::AgentId;

use crate::actor::{int_of, rows, text_of};
use crate::error::{ErrorKind, StorageError};
use crate::probe::Capabilities;
use crate::queries;

/// Logical schema version written by this code.
pub const SCHEMA_VERSION: u32 = 1;

/// Which of the two databases a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Knowledge,
    Sessions,
}

impl Role {
    pub const BOTH: [Role; 2] = [Role::Knowledge, Role::Sessions];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Knowledge => "knowledge",
            Self::Sessions => "sessions",
        }
    }
}

/// What `:TacSchema` holds, as read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SchemaRecord {
    pub role: String,
    pub agent_id: String,
    pub schema_version: i64,
    pub capabilities: Option<String>,
}

/// Why a database is refused at open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SchemaProblem {
    Mismatch(String),
    TooNew(i64),
}

pub(crate) fn schema_params(
    role: Role,
    agent: &AgentId,
    created_at_ms: i64,
    tacdb_build: &str,
    capabilities: &Capabilities,
) -> DataParams {
    DataParams::from([
        (
            "role".to_owned(),
            DataValue::String(role.as_str().to_owned()),
        ),
        (
            "agent_id".to_owned(),
            DataValue::String(agent.as_str().to_owned()),
        ),
        (
            "schema_version".to_owned(),
            DataValue::Int(i64::from(SCHEMA_VERSION)),
        ),
        ("created_at".to_owned(), DataValue::Int(created_at_ms)),
        (
            "tacdb_build".to_owned(),
            DataValue::String(tacdb_build.to_owned()),
        ),
        (
            "capabilities".to_owned(),
            DataValue::String(capabilities.to_json()),
        ),
    ])
}

/// Reads the single `:TacSchema` node. None when absent; Data error when duplicated.
pub(crate) async fn read(tx: &mut Transaction<'_>) -> Result<Option<SchemaRecord>, StorageError> {
    let found = rows(tx, &queries::SCHEMA_READ, &DataParams::new()).await?;
    match found.as_slice() {
        [] => Ok(None),
        [row] => Ok(Some(SchemaRecord {
            role: text_of(&row[0], "role")?,
            agent_id: text_of(&row[1], "agent_id")?,
            schema_version: int_of(&row[2], "schema_version")?,
            capabilities: match &row[3] {
                DataValue::Null => None,
                value => Some(text_of(value, "capabilities")?),
            },
        })),
        _ => Err(StorageError::new(
            ErrorKind::Data,
            "two :TacSchema nodes in one database",
        )),
    }
}

impl SchemaRecord {
    /// SPEC §10.2.1 and §10.3.2 step 4: same role, same agent, supported version.
    pub(crate) fn check(&self, role: Role, agent: &AgentId) -> Result<(), SchemaProblem> {
        if self.role != role.as_str() {
            return Err(SchemaProblem::Mismatch(format!(
                "file has role {:?}, expected {:?}",
                self.role,
                role.as_str()
            )));
        }
        if self.agent_id != agent.as_str() {
            return Err(SchemaProblem::Mismatch(format!(
                "file belongs to agent {:?}, expected {:?}",
                self.agent_id,
                agent.as_str()
            )));
        }
        let supported = i64::from(SCHEMA_VERSION);
        if self.schema_version > supported {
            return Err(SchemaProblem::TooNew(self.schema_version));
        }
        if self.schema_version < supported {
            return Err(SchemaProblem::Mismatch(format!(
                "schema version {} has no migration to {supported}",
                self.schema_version
            )));
        }
        Ok(())
    }
}
