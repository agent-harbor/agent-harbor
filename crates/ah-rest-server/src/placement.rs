// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Work declares what it needs; the server places it — M19,
//! `Task-Orchestration-SDK.md` §"Requirements, not resources".
//!
//! ## The rule
//!
//! A unit of work may declare **what it needs**. It may not name **what to
//! use**. That is a materially weaker claim than "a node cannot influence
//! placement at all", and the weaker claim is the correct one: an MSI must be
//! built on Windows, a Metal shader test needs `gpu.metal`, a
//! desktop-automation check needs a display. A Manager that cannot say so does
//! not become safe — it becomes one that dispatches the Windows build to a
//! Linux executor and reports the failure as a code defect.
//!
//! ## Why the envelope still holds
//!
//! The reachable set is fixed at TASK CREATION. The task's own `requires` —
//! the top-level create-task field, beside `fleet` — is the outer bound; a
//! `spawnSession` call or a graph node adds its own
//! `requires`, and the two are matched TOGETHER as a conjunction. Adding a
//! requirement can only ever narrow a candidate set, never widen one, so a
//! Manager asking for `gpu.cuda` on a CUDA-less fleet gets
//! [`ServerError::NoMatchingExecutor`] naming `gpu.cuda` — not a GPU.
//!
//! ## One matcher, not two
//!
//! Everything here delegates to [`ExecutorPlacementMatcher::find_candidates`],
//! the M8.f loop that already implements Executor-Enrollment §6.8. A second
//! matcher that disagreed with it about `version_req` or
//! `attribute_constraints` would disagree in the direction that PLACES work
//! rather than refusing it, which is the failure this module exists to remove.
//! Nothing in this file compares a `RequiredFeature` to a `FeatureDescriptor`.
//!
//! ## Tiers
//!
//! `tier` is the same idea for agent and model selection. `agents[]` maps tier
//! names to concrete agents at task creation; a Manager names the tier and the
//! server resolves it. A Manager naming `o3` would be an escalation; a Manager
//! naming `heavy` is a judgment about the work, resolved against a mapping the
//! USER wrote. An unknown tier is REFUSED — a fallback to the most capable
//! agent would be a privilege escalation with a friendly name.
//!
//! The indirection is kept even when a deployment has exactly one agent.
//! Collapsing it there would mean the API shape changes the day a second agent
//! is added.

use std::collections::BTreeMap;
use std::sync::Arc;

use ah_domain_types::AgentChoice;
use ah_domain_types::executor_features::RequiredFeature;
use ah_local_db::placement::{ExecutorPlacementMatcher, PlacementError};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};

use crate::error::{ServerError, ServerResult};
use crate::executor_presence::PresenceScope;

/// The label a tier-resolved session carries.
///
/// The TIER is safe to disclose — the Manager chose it. What is not is which
/// agent backs it, which is why this label's presence makes
/// [`redact_tier_backed_agent`] blank the reported agent.
pub const TIER_LABEL: &str = "sdk.tier";

// ---------------------------------------------------------------------------
// The record
// ---------------------------------------------------------------------------

/// What the server decided for one session, kept where the SDK cannot read it.
///
/// This is M20's "placement is observable to the test and NOT to the client":
/// the SDK surface never reports an executor or a model, and this record — read
/// through `GET /api/v1/tasks/{id}/placements`, which the SDK allowlist refuses
/// — reports both.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlacementRecord {
    /// The session that was placed.
    pub session_id: String,
    /// Its task.
    pub task_id: String,
    /// The graph node that admitted it, when it came from a plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// The session's role.
    pub role: String,
    /// The tier the caller named, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// The agent software the tier resolved to.
    pub agent: String,
    /// The model that agent was given.
    pub model: String,
    /// The executor the matcher chose. `None` when nothing constrained
    /// placement, in which case the existing launch path chooses as before —
    /// which is exactly why a task that declares nothing is unchanged by M19.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_id: Option<String>,
    /// The conjunction that was matched: the task's envelope plus the node's
    /// own requirements.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_features: Vec<RequiredFeature>,
}

/// What the user fixed at task creation, and which nothing afterwards widens.
#[derive(Debug, Clone, Default)]
pub struct TaskEnvelope {
    /// The create-task `requires` — the outer capability bound.
    pub requires: Vec<RequiredFeature>,
    /// `agents[]`'s tier mapping. Empty when the task declared no tiers.
    pub tiers: BTreeMap<String, AgentChoice>,
}

/// How a named tier resolved.
#[derive(Debug, Clone, PartialEq)]
pub enum TierResolution {
    /// The task declared this tier; here is the agent it named.
    Resolved(Box<AgentChoice>),
    /// The task declared NO tiers at all, so every tier resolves to its
    /// default agent and no existing task changes behaviour.
    NoTiersDeclared,
    /// The task declared tiers and this is not one of them. Refused, never
    /// resolved to "the best available".
    Unknown {
        /// The tiers this task DOES declare, so the caller can correct itself
        /// without having to enumerate the agent set.
        declared: Vec<String>,
    },
}

// ---------------------------------------------------------------------------
// The registry
// ---------------------------------------------------------------------------

/// Per-task envelopes and per-session placement records.
///
/// **Process-local.** The envelope is re-registered by `create_task`, so a task
/// created before a daemon restart loses its tier map; a `tier` named after
/// that resolves to the task's DEFAULT agent rather than to the tier's agent.
/// That direction is deliberate — the fallback is toward the least privileged
/// answer, never toward the most capable one — but it is a real gap and is
/// recorded as such rather than papered over.
#[derive(Debug, Default)]
pub struct PlacementRegistry {
    envelopes: DashMap<String, TaskEnvelope>,
    records: DashMap<String, PlacementRecord>,
}

impl PlacementRegistry {
    /// Construct an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record what a task was created with.
    ///
    /// `agents` supplies the tier mapping; entries with no `tier` take part in
    /// nothing. `requires` is the task's capability bound.
    pub fn register_task(
        &self,
        task_id: &str,
        requires: Vec<RequiredFeature>,
        agents: &[AgentChoice],
    ) {
        let mut tiers = BTreeMap::new();
        for agent in agents {
            if let Some(tier) = agent.tier.as_ref().map(|t| t.trim()).filter(|t| !t.is_empty()) {
                // FIRST declaration wins. A duplicate is the user's own
                // ambiguity, and resolving it to the LAST entry would make the
                // answer depend on array order in a list nobody thinks of as
                // ordered.
                tiers.entry(tier.to_string()).or_insert_with(|| agent.clone());
            }
        }
        self.envelopes.insert(task_id.to_string(), TaskEnvelope { requires, tiers });
    }

    /// The capability bound this task was created with.
    pub fn task_requires(&self, task_id: &str) -> Vec<RequiredFeature> {
        self.envelopes.get(task_id).map(|e| e.requires.clone()).unwrap_or_default()
    }

    /// Resolve a tier name against the task's `agents[]`.
    pub fn resolve_tier(&self, task_id: &str, tier: &str) -> TierResolution {
        let Some(envelope) = self.envelopes.get(task_id) else {
            return TierResolution::NoTiersDeclared;
        };
        if envelope.tiers.is_empty() {
            return TierResolution::NoTiersDeclared;
        }
        match envelope.tiers.get(tier) {
            Some(agent) => TierResolution::Resolved(Box::new(agent.clone())),
            None => TierResolution::Unknown {
                declared: envelope.tiers.keys().cloned().collect(),
            },
        }
    }

    /// Store what was decided for one session.
    pub fn record(&self, record: PlacementRecord) {
        self.records.insert(record.session_id.clone(), record);
    }

    /// Every placement made for a task, ordered by session id for stability.
    pub fn records_for_task(&self, task_id: &str) -> Vec<PlacementRecord> {
        let mut found: Vec<PlacementRecord> = self
            .records
            .iter()
            .filter(|entry| entry.value().task_id == task_id)
            .map(|entry| entry.value().clone())
            .collect();
        found.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        found
    }

    /// The placement made for one session, if any.
    pub fn record_for_session(&self, session_id: &str) -> Option<PlacementRecord> {
        self.records.get(session_id).map(|entry| entry.value().clone())
    }
}

// ---------------------------------------------------------------------------
// Placement
// ---------------------------------------------------------------------------

/// The conjunction of the task's envelope and the work's own requirements.
///
/// Concatenation, not override: a node cannot drop a requirement the task was
/// created with. This is the whole of "requirements select AMONG what the user
/// provisioned; they cannot add to it".
pub fn effective_requirements(
    task_requires: &[RequiredFeature],
    work_requires: &[RequiredFeature],
) -> Vec<RequiredFeature> {
    let mut all = task_requires.to_vec();
    for required in work_requires {
        if !all.contains(required) {
            all.push(required.clone());
        }
    }
    all
}

/// Choose an executor for `required_features`, or refuse naming what is unmet.
///
/// Returns `Ok(None)` when nothing is required: an unconstrained session is
/// placed by the existing launch path exactly as it was before M19, so no
/// existing task changes behaviour. Running the matcher's identity filter here
/// would instead make every session in a deployment with no enrolled executors
/// fail, which is a behaviour change charged to a feature nobody used.
///
/// `presence`, when supplied, applies Executor-Enrollment.md §6.7.1's placement
/// rule on top of the capability match: an executor that is **not** `Available`
/// receives no new placements. See [`drop_executors_not_accepting_placements`]
/// for why a *missing* presence row is not a refusal. `presence_scope` names
/// whose executor a candidate id is ([`PresenceScope::for_request`] of the
/// placing org), so another organization's executor under the same id never
/// decides this placement.
///
/// `scope` carries the org and the **requesting principal**, and applies
/// Executor-Enrollment.md §2.4.5's owner scoping through
/// [`ExecutorPlacementMatcher::with_owner_scope`]: a self-enrolled machine is a
/// candidate only for its enrolling user, or for a live member of a team that
/// user widened it to with `ah enroll share --team`. The scope is a required
/// argument rather than an option because "we could not work out who this is
/// for" must fail closed — and it can only fail closed if every caller is made
/// to answer the question.
///
/// The match runs inside the signed transaction of the scope's organization
/// ([`ah_local_db::Database::begin_tenant_tx`]). On the hosted backend the
/// inventory (`executor_features`, keyed by the org of each executor's issued
/// SVID), the widening grants (`executor_team_authorizations`) and the live
/// team memberships (`team_members`) are all under forced tenant row-level
/// security: read on the bare request pool they are empty, and every
/// requirement would be refused. In the signed transaction the matcher sees
/// exactly this organization's executors, so another organization's executor
/// is never a candidate whatever its advertised features or authorization
/// rows say. The transaction only reads; it ends before the presence registry
/// is consulted.
pub async fn choose_executor(
    db: &ah_local_db::Database,
    required_features: &[RequiredFeature],
    presence: Option<&crate::executor_presence::ExecutorPresenceRegistry>,
    presence_scope: &PresenceScope,
    scope: &ah_local_db::placement::PlacementScope,
) -> ServerResult<Option<String>> {
    if required_features.is_empty() {
        return Ok(None);
    }
    let store_error =
        |detail: String| ServerError::Internal(format!("placement store error: {detail}"));
    let matcher = ExecutorPlacementMatcher::new(db.pool()).with_owner_scope(scope.clone());
    let mut tx = db
        .begin_tenant_tx(&scope.org_id)
        .await
        .map_err(|error| store_error(error.to_string()))?;
    let matched = matcher.find_candidates_on(&mut tx, required_features).await;
    tx.commit().await.map_err(|error| store_error(error.to_string()))?;
    match matched {
        // The candidate list is already sorted score-desc then id-asc, so the
        // head is the placement and the order is stable across runs.
        Ok(candidates) => {
            let matched = candidates.len();
            let eligible =
                drop_executors_not_accepting_placements(candidates, presence, presence_scope).await;
            if eligible.is_empty() && matched > 0 {
                // Every executor that COULD do this work is degraded or worse.
                // That is not "no executor advertises the feature" — saying so
                // would send an operator hunting for a capability that is
                // installed and simply unreachable right now — and it is not
                // `Ok(None)` either, which the caller reads as "place it
                // anywhere" and would land the work on the degraded host the
                // filter just excluded.
                return Err(ServerError::ServiceUnavailable(format!(
                    "{matched} executor(s) satisfy this work's requirements but none is \
                     currently accepting placements (Executor-Enrollment.md §6.7.1: new \
                     placements stop at `Degraded`)"
                )));
            }
            Ok(eligible.into_iter().next().map(|c| c.executor_id))
        }
        Err(PlacementError::NoMatchingExecutor { unmet }) => {
            Err(ServerError::NoMatchingExecutor { unmet })
        }
        Err(PlacementError::StoreError(detail)) => Err(store_error(detail)),
    }
}

/// Drop every candidate the presence registry says is not accepting new work.
///
/// Executor-Enrollment.md §6.7.1 makes `Degraded` the point at which new
/// placements stop — "existing sessions continue to be billed; no new
/// placements" — and says nothing about how the executor was enrolled, which is
/// Fleet Connect M3's "placement stops immediately on `Degraded` regardless of
/// source; only the alerting differs". The filter therefore reads presence and
/// never reads provenance.
///
/// An executor with **no** presence row is kept. The registry only ever holds
/// executors that completed a fleet QUIC `Hello` against this process; a
/// deployment whose work runs on locally-configured hosts has an empty registry,
/// and treating "absent" as "degraded" there would refuse every placement in the
/// name of a liveness signal nobody is producing.
///
/// A candidate's presence is the presence of the executor `scope` resolves its
/// id to: the placing organization's (or an untenanted local one). An attested
/// executor id is not unique across organizations, so another organization's
/// degraded executor under the same id never withholds this organization's
/// placement, and its available one never admits it.
pub async fn drop_executors_not_accepting_placements(
    candidates: Vec<ah_local_db::placement::PlacementCandidate>,
    presence: Option<&crate::executor_presence::ExecutorPresenceRegistry>,
    scope: &PresenceScope,
) -> Vec<ah_local_db::placement::PlacementCandidate> {
    let Some(presence) = presence else {
        return candidates;
    };
    let mut kept = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        match presence.accepts_new_placements_in(&candidate.executor_id, scope).await {
            Some(false) => {
                tracing::info!(
                    component = "placement",
                    executor_id = %candidate.executor_id,
                    "executor is not `Available`; withholding new placements (§6.7.1)"
                );
            }
            _ => kept.push(candidate),
        }
    }
    kept
}

/// Blank the reported agent when a session's agent came from a tier.
///
/// "The Manager never learns which agent or model backs a tier" is a property
/// of what the SDK ANSWERS, not only of what it accepts. Without this, a
/// Manager could enumerate the agent set by spawning one session per tier and
/// reading the agent back off the response — `requires` and `tier` are
/// write-only inputs to placement, and this is where "write-only" is enforced
/// on the way out.
///
/// A session whose agent was named DIRECTLY is untouched: the caller already
/// knows what it asked for, and blanking it would tell no one anything.
///
/// An operation's EXECUTION session (`sdk.execution`) runs no agent at all, so
/// the agent its record carries for shape is withheld the same way: showing it
/// would claim an agent ran.
pub fn redact_tier_backed_agent(
    labels: &std::collections::HashMap<String, String>,
    agent: Option<String>,
) -> Option<String> {
    if labels.contains_key(TIER_LABEL)
        || labels.contains_key(crate::task_operations::EXECUTION_LABEL)
    {
        None
    } else {
        agent
    }
}

/// A shared registry handle.
pub type SharedPlacementRegistry = Arc<PlacementRegistry>;

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};

    fn agent(software: AgentSoftware, model: &str, tier: Option<&str>) -> AgentChoice {
        AgentChoice {
            agent: AgentSoftwareBuild {
                software,
                version: "latest".to_string(),
            },
            model: model.to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: tier.map(str::to_string),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_task_declaring_no_tiers_resolves_every_tier_to_its_agent() {
        let registry = PlacementRegistry::new();
        registry.register_task(
            "task-1",
            Vec::new(),
            &[agent(AgentSoftware::Claude, "sonnet", None)],
        );
        assert_eq!(
            registry.resolve_tier("task-1", "heavy"),
            TierResolution::NoTiersDeclared
        );
        assert_eq!(
            registry.resolve_tier("task-1", "anything-at-all"),
            TierResolution::NoTiersDeclared
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_tier_is_refused_rather_than_resolved_to_the_most_capable_agent() {
        let registry = PlacementRegistry::new();
        registry.register_task(
            "task-1",
            Vec::new(),
            &[
                agent(AgentSoftware::Claude, "haiku", Some("cheap")),
                agent(AgentSoftware::Claude, "opus", Some("heavy")),
            ],
        );
        match registry.resolve_tier("task-1", "ultra") {
            TierResolution::Unknown { declared } => {
                assert_eq!(declared, vec!["cheap".to_string(), "heavy".to_string()]);
            }
            other => panic!("an unknown tier must be refused, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_declared_tier_resolves_to_the_agent_the_user_named() {
        let registry = PlacementRegistry::new();
        registry.register_task(
            "task-1",
            Vec::new(),
            &[
                agent(AgentSoftware::Claude, "haiku", Some("cheap")),
                agent(AgentSoftware::Codex, "gpt-5", Some("heavy")),
            ],
        );
        match registry.resolve_tier("task-1", "heavy") {
            TierResolution::Resolved(choice) => {
                assert_eq!(choice.agent.software, AgentSoftware::Codex);
                assert_eq!(choice.model, "gpt-5");
            }
            other => panic!("expected a resolution, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_nodes_requirements_are_added_to_the_tasks_and_never_replace_them() {
        let task: Vec<RequiredFeature> =
            serde_json::from_value(serde_json::json!([{"feature": "os.linux"}])).unwrap();
        let node: Vec<RequiredFeature> =
            serde_json::from_value(serde_json::json!([{"feature": "gpu.cuda"}])).unwrap();
        let effective = effective_requirements(&task, &node);
        assert_eq!(effective.len(), 2);
        assert_eq!(effective[0].name.as_str(), "os.linux");
        assert_eq!(effective[1].name.as_str(), "gpu.cuda");

        // A node re-stating the task's own requirement does not duplicate it,
        // and — the part that matters — cannot drop it either.
        let restated = effective_requirements(&task, &task);
        assert_eq!(restated, task);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_tier_backed_session_does_not_report_which_agent_backs_it() {
        let mut labels = std::collections::HashMap::new();
        assert_eq!(
            redact_tier_backed_agent(&labels, Some("claude".to_string())),
            Some("claude".to_string()),
            "a directly-named agent is echoed: the caller already knows it"
        );
        labels.insert(TIER_LABEL.to_string(), "heavy".to_string());
        assert_eq!(
            redact_tier_backed_agent(&labels, Some("claude".to_string())),
            None,
            "a tier-resolved session must not disclose the agent behind the tier"
        );
    }
}
