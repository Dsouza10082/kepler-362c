//! Derived file names of an agent (SPEC §10.2.1).

use std::path::{Path, PathBuf};

use xt_domain::ids::AgentId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPaths {
    pub data_root: PathBuf,
    pub dir: PathBuf,
    pub knowledge: PathBuf,
    pub sessions: PathBuf,
}

impl AgentPaths {
    /// `<root>/<id>/<id>_knowledge.tacdb` and `<root>/<id>/<id>_sessions.tacdb`.
    pub fn new(data_root: &Path, agent: &AgentId) -> Self {
        let dir = data_root.join(agent.as_str());
        Self {
            data_root: data_root.to_path_buf(),
            knowledge: dir.join(format!("{}_knowledge.tacdb", agent.as_str())),
            sessions: dir.join(format!("{}_sessions.tacdb", agent.as_str())),
            dir,
        }
    }
}
