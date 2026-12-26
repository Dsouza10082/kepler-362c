//! Plans of simulated writes and their stable hash.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::ids::PlanId;
use crate::knowledge::canonical_json;

/// Preimage marker for a path that does not exist.
pub const ABSENT: &str = "absent";

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum SimTool {
    #[serde(rename = "sim.read")]
    Read,
    #[serde(rename = "sim.write")]
    Write,
    #[serde(rename = "sim.verify")]
    Verify,
}

impl SimTool {
    pub fn as_str(self) -> &'static str {
        match self {
            SimTool::Read => "sim.read",
            SimTool::Write => "sim.write",
            SimTool::Verify => "sim.verify",
        }
    }
}

/// One `sim.write` step (S1 steps are writes only).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlanStep {
    pub step: u32,
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VerifyCheck {
    pub path: String,
    pub contains: String,
}

/// What the provider proposes, before preimages are captured.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlanDraft {
    pub steps: Vec<PlanStep>,
    pub checks: Vec<VerifyCheck>,
}

impl PlanDraft {
    /// Paths written by the steps, without repetition, in order of first appearance.
    pub fn write_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = Vec::new();
        for step in &self.steps {
            if !paths.contains(&step.path) {
                paths.push(step.path.clone());
            }
        }
        paths
    }
}

/// A plan revision, with the preimage (sha256 hex or `ABSENT`) of every written path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Plan {
    pub plan_id: PlanId,
    pub revision: u32,
    pub steps: Vec<PlanStep>,
    pub checks: Vec<VerifyCheck>,
    pub preimages: BTreeMap<String, String>,
}

impl Plan {
    /// sha256 hex of `canonical_json(serde_json::to_value(self))`.
    pub fn plan_hash(&self) -> String {
        let value = serde_json::to_value(self).expect("Plan always serializes to JSON");
        // Every field is typed: ids are UUID strings, `revision` and `step` are u32 (far
        // below 2^53), the rest are strings. No serde_json::Value nor u64/i64 can reach JCS.
        let jcs = canonical_json(&value).expect("plan fields are typed and JCS-safe");
        hex::encode(Sha256::digest(jcs.as_bytes()))
    }

    /// The draft this plan was built from.
    pub fn draft(&self) -> PlanDraft {
        PlanDraft {
            steps: self.steps.clone(),
            checks: self.checks.clone(),
        }
    }

    /// Paths written by the plan, without repetition.
    pub fn write_paths(&self) -> Vec<String> {
        self.draft().write_paths()
    }

    /// Preimage expected by step `index` (0-based): the plan's preimage on the first
    /// write of a path, `None` on later writes of the same path.
    pub fn expected_preimage(&self, index: usize) -> Option<String> {
        let step = self.steps.get(index)?;
        let earlier = self.steps[..index].iter().any(|s| s.path == step.path);
        if earlier {
            None
        } else {
            Some(
                self.preimages
                    .get(&step.path)
                    .cloned()
                    .unwrap_or_else(|| ABSENT.to_owned()),
            )
        }
    }
}
