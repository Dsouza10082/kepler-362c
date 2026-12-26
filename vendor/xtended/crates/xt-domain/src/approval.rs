//! Approval grants (SPEC §2.1, spec-mãe §11.5).

use std::collections::BTreeMap;

use crate::ids::{GrantId, MessageId, PlanId, SessionId};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GrantOrigin {
    ApiApproval { request_id: String },
    Message { message_id: MessageId },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ApprovalGrant {
    pub grant_id: GrantId,
    pub principal_id: String,
    pub session_id: SessionId,
    pub plan_id: PlanId,
    pub plan_revision: u32,
    pub plan_hash: String,
    /// Tool names, e.g. `["sim.write"]`.
    pub actions: Vec<String>,
    /// Paths covered.
    pub resources: Vec<String>,
    /// S1: `{"policy": "s1"}`.
    pub policy_versions: BTreeMap<String, String>,
    pub preimage_digests: BTreeMap<String, String>,
    pub expires_at_ms: Option<i64>,
    pub origin: GrantOrigin,
    pub granted_at_ms: i64,
}

impl ApprovalGrant {
    /// True when the grant still authorizes `action` on `path` for the plan with `plan_hash` at `now_ms`.
    pub fn permits(&self, plan_hash: &str, action: &str, path: &str, now_ms: i64) -> bool {
        self.plan_hash == plan_hash
            && self.actions.iter().any(|a| a == action)
            && self.resources.iter().any(|r| r == path)
            && self.expires_at_ms.is_none_or(|expires| now_ms < expires)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ApprovalRequest {
    pub principal_id: String,
    pub plan_revision: u32,
    pub plan_hash: Option<String>,
    pub request_id: String,
    pub expires_at_ms: Option<i64>,
}
