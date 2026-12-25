//! DecisionEngine (SPEC §2.2; S1 index §4.9 "Quem completa o DecisionRequest"; S2a index §4.6).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;
use xt_domain::ankd::{ANKD_COMPARISON_RESPONSE_MARKER, split_ankd_comparison_answer};
use xt_domain::event::{ManagedToolActivity, Phase, Provenance};
use xt_domain::ids::RunId;
use xt_domain::knowledge::{DEFAULT_PERSONA_KEY, Kind, KnowledgePin, Revision, SYSTEM_PROMPT_KEY};
use xt_domain::ports::{
    Decision, DecisionReply, DecisionRequest, DeltaSink, FailureKind, GenerationPort,
    InstructionSegment, KnowledgeSource, Observation, PinnedItem, ProviderFailure,
};
use xt_domain::reducer::{Input, reasons};

use crate::runtime::SessionItem;

pub struct DecisionEngine {
    knowledge: Arc<dyn KnowledgeSource>,
    provider: Arc<dyn GenerationPort>,
    deadline_ms: u64,
}

impl DecisionEngine {
    pub fn new(
        knowledge: Arc<dyn KnowledgeSource>,
        provider: Arc<dyn GenerationPort>,
        deadline_ms: u64,
    ) -> Self {
        Self {
            knowledge,
            provider,
            deadline_ms,
        }
    }

    /// Reads, by the turn's pins, persona/build, training/system_prompt, the other training/* by
    /// key, then every model/* and route/* by key, and fills `instructions` (with the
    /// `model_selector` of each training), `models` and `routes`. The deadline covers the read and
    /// the generation: past it the decision is `(Exhausted, decision_timeout)`; a failed read is
    /// `(Unavailable, knowledge_unavailable)`. `request.recalled` goes as the reducer built it.
    // ProviderFailure carries the step's Provenance by value (index §4.1.5), well over clippy's
    // 128-byte limit for an Err; the error is built once per step, so its size does not matter.
    #[allow(clippy::result_large_err)]
    pub async fn decide(
        &self,
        mut request: DecisionRequest,
        pins: &[KnowledgePin],
        deltas: DeltaSink,
    ) -> Result<DecisionReply, ProviderFailure> {
        let (question, comparison) = split_ankd_comparison_answer(&request.user_text);
        if question.len() != request.user_text.len() {
            let provenance = Provenance::new("ankd-comparison", None, None);
            if let Some(text) = comparison
                && request.step == 0
                && request.phase == Phase::Inspecting
                && request.observations.is_empty()
                && request.plan.is_none()
            {
                // Publish only through the reducer, which can discard an obsolete run.
                return Ok(DecisionReply {
                    decision: Decision::Answer { text },
                    provenance,
                });
            }
            return Err(
                ProviderFailure::new(FailureKind::Rejected, reasons::INVALID_DECISION)
                    .with_provenance(provenance),
            );
        }
        for observation in &mut request.observations {
            if let Observation::Steer { text } = observation
                && let Some((question, _)) = text.split_once(ANKD_COMPARISON_RESPONSE_MARKER)
            {
                text.truncate(question.len());
            }
        }
        let work = async move {
            let wanted: Vec<KnowledgePin> = pins
                .iter()
                .filter(|p| is_read(p.kind, &p.key))
                .cloned()
                .collect();
            let revisions = if wanted.is_empty() {
                Vec::new()
            } else {
                self.knowledge.pinned(&wanted).await.map_err(|error| {
                    tracing::warn!(%error, "pinned knowledge read failed");
                    ProviderFailure::new(FailureKind::Unavailable, reasons::KNOWLEDGE_UNAVAILABLE)
                })?
            };
            request.models = pinned_items(&revisions, Kind::Model);
            request.routes = pinned_items(&revisions, Kind::Route);
            request.instructions = instructions(revisions);
            self.provider.decide(request, deltas).await
        };
        match tokio::time::timeout(Duration::from_millis(self.deadline_ms), work).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!(deadline_ms = self.deadline_ms, "decision deadline exceeded");
                Err(ProviderFailure::new(
                    FailureKind::Exhausted,
                    reasons::DECISION_TIMEOUT,
                ))
            }
        }
    }

    /// `decide` with a DeltaSink over the session's live channel, mapped to the reducer input.
    pub async fn run(
        &self,
        run_id: RunId,
        request: DecisionRequest,
        pins: &[KnowledgePin],
        live: &broadcast::Sender<SessionItem>,
    ) -> Input {
        self.run_with_sink(run_id, request, pins, delta_sink(live.clone()))
            .await
    }

    pub(crate) async fn run_with_sink(
        &self,
        run_id: RunId,
        request: DecisionRequest,
        pins: &[KnowledgePin],
        deltas: DeltaSink,
    ) -> Input {
        Input::DecisionCompleted {
            run_id,
            result: self.decide(request, pins, deltas).await,
        }
    }

    pub(crate) async fn recover_managed_tools(
        &self,
        activities: Vec<ManagedToolActivity>,
    ) -> Vec<ManagedToolActivity> {
        self.provider.recover_managed_tools(activities).await
    }
}

/// The step's sink: every delta goes into the session's live channel (S2a index §4.6). A send
/// with no receiver (nobody follows the session) is ignored; `broadcast::Sender::send` never
/// blocks.
pub fn delta_sink(live: broadcast::Sender<SessionItem>) -> DeltaSink {
    DeltaSink::new(move |event| {
        let _ = live.send(SessionItem::Delta(event));
    })
}

/// persona/build, then training/system_prompt, then the other training/* by key. Nothing else.
/// Each training segment carries the `model_selector` of its revision (S2a spec §5.2). A training
/// whose stored meta is not JSON is left out, with a warning: sent with no selector it would match
/// every profile, remote ones included. The exception is training/system_prompt, which always goes
/// (the decider ignores its selector): with an unreadable meta it is sent with no selector, and the
/// warning is still logged.
pub fn instructions(revisions: Vec<Revision>) -> Vec<InstructionSegment> {
    let mut ranked: Vec<((u8, String), Option<String>, Revision)> = revisions
        .into_iter()
        .filter_map(|r| {
            let rank = rank(r.kind, &r.key)?;
            match model_selector(&r) {
                Ok(selector) => Some((rank, selector, r)),
                Err(error) => {
                    warn_unreadable_meta(&r, &error);
                    (r.key == SYSTEM_PROMPT_KEY).then_some((rank, None, r))
                }
            }
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0));
    ranked
        .into_iter()
        .map(|(_, model_selector, r)| InstructionSegment {
            model_selector,
            kind: r.kind,
            key: r.key,
            revision: r.revision,
            sha256: r.sha256,
            content: r.content,
        })
        .collect()
}

/// The `kind` revisions as pinned items (key, revision, sha256 and the meta), by key.
pub fn pinned_items(revisions: &[Revision], kind: Kind) -> Vec<PinnedItem> {
    let mut items: Vec<PinnedItem> = revisions
        .iter()
        .filter(|r| r.kind == kind)
        .map(|r| PinnedItem {
            key: r.key.clone(),
            revision: r.revision,
            sha256: r.sha256.clone(),
            // A stored meta is JCS JSON; a broken one (logged) reaches the decider as null and
            // fails its check there: a route to it is route_invalid (the step goes to the local
            // model), and a broken local profile is provider_unavailable.
            meta: serde_json::from_str(&r.meta_jcs).unwrap_or_else(|error| {
                warn_unreadable_meta(r, &error);
                serde_json::Value::Null
            }),
        })
        .collect();
    items.sort_by(|a, b| a.key.cmp(&b.key));
    items
}

/// `training.meta.model_selector`; None for other kinds and for a null selector; Err when the
/// training's stored meta is not JSON.
fn model_selector(revision: &Revision) -> Result<Option<String>, serde_json::Error> {
    if revision.kind != Kind::Training {
        return Ok(None);
    }
    let meta: serde_json::Value = serde_json::from_str(&revision.meta_jcs)?;
    Ok(meta
        .get("model_selector")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string))
}

fn warn_unreadable_meta(revision: &Revision, error: &serde_json::Error) {
    tracing::warn!(
        kind = revision.kind.as_str(),
        key = %revision.key,
        %error,
        "stored meta is not JSON"
    );
}

/// The pins the decision reads: the instructions plus every model/* and route/*.
fn is_read(kind: Kind, key: &str) -> bool {
    rank(kind, key).is_some() || matches!(kind, Kind::Model | Kind::Route)
}

fn rank(kind: Kind, key: &str) -> Option<(u8, String)> {
    match kind {
        Kind::Persona if key == DEFAULT_PERSONA_KEY => Some((0, String::new())),
        Kind::Training if key == SYSTEM_PROMPT_KEY => Some((1, String::new())),
        Kind::Training => Some((2, key.to_string())),
        _ => None,
    }
}
