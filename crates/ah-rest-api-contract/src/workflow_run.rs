// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wire contract of durable workflow-graph RUNS — `specs/Graph-Workflows.md`
//! §"Lowering and durable execution", milestone GW4 of
//! `milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org`.
//!
//! A run executes one pinned [`WorkflowDefinition`] (its canonical digest is
//! the run's revision) with typed input, on one task. The server lowers the
//! definition's structured control — sequences, conditions, joins, for-each,
//! waits and repeat-until — into acyclic ROUNDS of node INSTANCES; every
//! operation node becomes a durable operation of the task
//! (`/api/v1/tasks/{taskId}/operations`, contract [`crate::workflow`]) whose
//! scope names the run and the definition revision, so a run shares
//! admission, placement, budgets, effects and recovery with program mode.
//!
//! | Route                                                         | What it does                              |
//! | ------------------------------------------------------------- | ----------------------------------------- |
//! | `POST /api/v1/tasks/{taskId}/workflow-runs`                   | start (or replay) a run                   |
//! | `GET  /api/v1/tasks/{taskId}/workflow-runs`                   | list the task's runs                      |
//! | `GET  /api/v1/tasks/{taskId}/workflow-runs/{runId}`           | the run and its node instances            |
//! | `GET  /api/v1/tasks/{taskId}/workflow-runs/{runId}/wait`      | hold until the run settles (≤ 60 s)       |
//! | `POST /api/v1/tasks/{taskId}/workflow-runs/{runId}/cancel`    | cancel the run (`If-Match` its ETag)      |
//!
//! **Identity.** A run's id is derived from its task and the caller's stable
//! key ([`workflow_run_id`]); a retry with the same key and the same request
//! (definition digest, asset bundle and input) is the same run, a different
//! request under that key is `operation_key_conflict`. A node instance's id is
//! derived from its run, its logical node id and the loop frames it runs in
//! ([`node_instance_id`]), so an instance keeps its identity across restarts
//! and a new iteration or item is a new instance.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::workflow::{
    BudgetShortfall, ContractError, ContractErrorCode, OperationCaller, OperationDisposition,
    WorkflowDefinition, hex_lower,
};

// ---------------------------------------------------------------------------
// Versions
// ---------------------------------------------------------------------------

/// The workflow-run contract version this build writes.
pub const WORKFLOW_RUN_CONTRACT_VERSION: u32 = 1;
/// Every workflow-run contract version this build reads.
pub const SUPPORTED_WORKFLOW_RUN_CONTRACT_VERSIONS: &[u32] = &[1];

/// The explicit lifecycle actions of a run, as advertised under
/// `contracts.workflowRuns.lifecycle`.
pub const WORKFLOW_RUN_LIFECYCLE_ACTIONS: [&str; 1] = ["cancel"];

/// The workflow-run contract as one server speaks it (`GET /sdk` →
/// `contracts.workflowRuns`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunsContract {
    /// Contract versions the server reads; it writes the highest.
    pub versions: Vec<u32>,
    /// Explicit lifecycle actions (`cancel`).
    pub lifecycle: Vec<String>,
    /// The completion gates a definition's `commandGate` may name that the
    /// server evaluates itself (`review`). Any other gate names a workflow
    /// command registered where the task's executions run.
    pub builtin_gates: Vec<String>,
}

/// The contract this build advertises.
pub fn workflow_runs_contract() -> WorkflowRunsContract {
    WorkflowRunsContract {
        versions: SUPPORTED_WORKFLOW_RUN_CONTRACT_VERSIONS.to_vec(),
        lifecycle: WORKFLOW_RUN_LIFECYCLE_ACTIONS.iter().map(|action| action.to_string()).collect(),
        builtin_gates: BUILTIN_GATES.iter().map(|gate| gate.to_string()).collect(),
    }
}

/// The completion gate the server evaluates itself: at least two distinct
/// reviewer instances of the final reviewed round succeeded with a clean
/// verdict, and none reported findings. A skipped, failed, cancelled,
/// blocked or deferred reviewer is neither clean nor dirty.
pub const REVIEW_GATE: &str = "review";

/// Every built-in gate.
pub const BUILTIN_GATES: [&str; 1] = [REVIEW_GATE];

/// Choose the workflow-run contract version for a request. As for operations,
/// there is no "closest version": a request is read only under exactly the
/// version it names.
pub fn negotiate_workflow_run_version(requested: u32) -> Result<u32, ContractError> {
    if SUPPORTED_WORKFLOW_RUN_CONTRACT_VERSIONS.contains(&requested) {
        Ok(requested)
    } else {
        Err(ContractError::new(
            ContractErrorCode::UnsupportedContractVersion,
            format!(
                "workflow-run contract version {requested} is not supported; this server reads \
                 {:?}",
                SUPPORTED_WORKFLOW_RUN_CONTRACT_VERSIONS
            ),
        )
        .with_field("contractVersion")
        .with_supported(
            SUPPORTED_WORKFLOW_RUN_CONTRACT_VERSIONS.iter().map(u32::to_string).collect(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// `POST /api/v1/tasks/{taskId}/workflow-runs`.
///
/// `definition` is the raw document: the server validates it with its own
/// validator (`compile_definition`, the one GW3 ships) against `assets`, the
/// bundle of script bytes the definition pins by digest, before anything is
/// recorded. The run pins the definition's canonical form and the bundle; a
/// running execution never sees an edit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartWorkflowRunRequest {
    pub contract_version: u32,
    /// The caller's stable name for this run within the task.
    pub key: String,
    pub definition: Value,
    /// Asset path → UTF-8 bytes, for every asset the definition lists.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<String, String>,
    /// The workflow's input, validated against its `inputSchema`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// The agent (a bare agent name, as `spawnSession` takes it) the run's
    /// `session` nodes launch when a node names no `tier`.
    ///
    /// A definition names no agent — the same definition runs under whatever
    /// agent its invocation chooses — and a task that names none of its own
    /// (an `ah exec` workflow task) leaves its sessions nothing to inherit, so
    /// the invocation that starts the run names it here, as a loop naming
    /// `agent` on each `spawnSession` does. Part of the run's identity (a
    /// replay must name the same one), recorded on the run, and admitted for
    /// each session exactly as a `spawnSession`'s named agent is. Absent: the
    /// task's own agent, as for any operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

/// The stable id of the run `key` names inside `task_id`.
pub fn workflow_run_id(task_id: &str, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ah.workflow-run.v1\0");
    for part in [task_id, key] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    format!("run_{}", hex_lower(&hasher.finalize()[..16]))
}

/// Whether `value` has the shape [`workflow_run_id`] produces. Checked before
/// an id from a URL is used for anything.
pub fn is_workflow_run_id(value: &str) -> bool {
    value.strip_prefix("run_").is_some_and(|hex| {
        hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// One loop frame an instance runs in: an iteration of a `repeatUntil`, or an
/// item of a `forEach`. A node's instance identity is its logical id plus the
/// frames of every loop that encloses it.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "loop", rename_all = "camelCase", deny_unknown_fields)]
pub enum InstanceFrame {
    /// Iteration `iteration` (1-based) of the repeat node `node`.
    Iteration { node: String, iteration: u32 },
    /// The item of the for-each node `node` whose stable key is `key`.
    Item { node: String, key: String },
}

impl InstanceFrame {
    /// The loop node this frame belongs to.
    pub fn node(&self) -> &str {
        match self {
            Self::Iteration { node, .. } | Self::Item { node, .. } => node,
        }
    }
}

/// The stable id of the instance of `node_id` in `frames` of run `run_id`.
///
/// The frames are hashed in their canonical JSON form, length-prefixed with
/// the other parts, so no choice of item key can collide with a different
/// (node, frames) split.
pub fn node_instance_id(run_id: &str, node_id: &str, frames: &[InstanceFrame]) -> String {
    let frames = serde_json::to_value(frames).map(|value| crate::workflow::canonical_json(&value));
    // A frame list always serializes; the fallback only keeps this total.
    let frames = frames.unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(b"ah.node-instance.v1\0");
    for part in [run_id, node_id, frames.as_str()] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    format!("ni_{}", hex_lower(&hasher.finalize()[..16]))
}

/// A readable path for an instance: the frames, then the node
/// (`promote[2]/campaign`, `review{api}/check`).
pub fn instance_path(node_id: &str, frames: &[InstanceFrame]) -> String {
    let mut path = String::new();
    for frame in frames {
        match frame {
            InstanceFrame::Iteration { node, iteration } => {
                path.push_str(&format!("{node}[{iteration}]/"));
            }
            InstanceFrame::Item { node, key } => path.push_str(&format!("{node}{{{key}}}/")),
        }
    }
    path.push_str(node_id);
    path
}

// ---------------------------------------------------------------------------
// Statuses
// ---------------------------------------------------------------------------

/// Where a run has got to.
///
/// `succeeded`, `failed` and `cancelled` are terminal. `blocked` is settled
/// but not terminal: the run cannot move without something changing — an
/// operation it waits on resumed or reconciled — or it can never move again
/// (a budget ran out, a condition is unknown), and its `blockers` say which.
/// A blocked run never claims convergence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum WorkflowRunStatus {
    Running,
    Blocked,
    Succeeded,
    Failed,
    Cancelled,
}

impl WorkflowRunStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }

    /// Terminal, or blocked.
    pub fn is_settled(self) -> bool {
        self.is_terminal() || self == Self::Blocked
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse the wire spelling.
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Running,
            Self::Blocked,
            Self::Succeeded,
            Self::Failed,
            Self::Cancelled,
        ]
        .into_iter()
        .find(|status| status.as_str() == value)
    }
}

impl std::fmt::Display for WorkflowRunStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a node instance has got to.
///
/// `succeeded`, `failed`, `skipped` and `cancelled` are terminal; only
/// `succeeded` carries a result. `blocked` and `deferred` mirror the
/// operation states of the same names (placement or an ambiguous effect, and
/// the task's spend ceiling) and a control instance is `blocked` when it can
/// make no decision (an unknown condition, an exhausted budget).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum NodeInstanceStatus {
    /// Materialized; waiting to be admitted (a concurrency slot, the
    /// operation it waits on to exist).
    Pending,
    Running,
    Succeeded,
    Failed,
    /// Never admitted: its parent stopped needing it.
    Skipped,
    Cancelled,
    Blocked,
    Deferred,
}

impl NodeInstanceStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Skipped | Self::Cancelled
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
            Self::Blocked => "blocked",
            Self::Deferred => "deferred",
        }
    }
}

impl std::fmt::Display for NodeInstanceStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

/// Why a run is blocked: one entry per obligation that cannot move.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunBlocker {
    /// `budget_exhausted`, `condition_unknown`, `placement_unsatisfied`,
    /// `effect_ambiguous`, …
    pub code: ContractErrorCode,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetShortfall>,
}

/// A run that started another one, outermost first: the run, and the node
/// instance whose execution the nested run descends from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunLineageEntry {
    pub task_id: String,
    pub run_id: String,
    pub node_id: String,
    pub instance_id: String,
}

/// One round of a run: the run's first materialization (round 0), or one
/// iteration of a repeat. Completed rounds and their evidence are preserved
/// when the next round is submitted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RoundRecord {
    pub round: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u32>,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
    /// How the round's body ended, once it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<NodeInstanceStatus>,
}

/// The run's budgets: what its definition's resource policy allows and what
/// the run has consumed, as of its last advance.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunBudgets {
    /// Repeat iterations started across the whole run.
    pub iterations_used: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u32>,
    /// Operation instances admitted and not yet settled.
    pub running_operations: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    /// Model tokens the run's sessions have spent (and, while live, reserved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_tokens_used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_tokens: Option<u64>,
    /// When the run's `maxDurationSeconds` runs out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
}

/// A reviewer instance the review gate did not count, and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UncountedReviewerEvidence {
    pub instance_id: String,
    pub node_id: String,
    pub status: NodeInstanceStatus,
    pub reason: String,
}

/// What the `review` gate found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReviewGateEvidence {
    /// The round whose reviewers were counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
    pub clean_reviewers: Vec<String>,
    pub dirty_reviewers: Vec<String>,
    pub uncounted_reviewers: Vec<UncountedReviewerEvidence>,
    pub required_clean_reviewers: usize,
}

/// How the run's completion was decided: its completion policy, the gate it
/// names and what the gate found. Present once the body completed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompletionEvidence {
    /// `none`, `outputPredicate` or `commandGate`.
    pub policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
    /// `Some(true)` passed, `Some(false)` refused, `None` undecided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passed: Option<bool>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewGateEvidence>,
    /// The instance that ran a command gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_instance: Option<String>,
}

/// What happened to a run, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunEventKind {
    RunStarted,
    RoundStarted,
    RoundSettled,
    InstanceMaterialized,
    InstanceAdmitted,
    InstanceSettled,
    DecisionRecorded,
    BudgetExhausted,
    Blocked,
    Unblocked,
    GateEvaluated,
    CancelRequested,
    RunSettled,
}

/// One entry of a run's durable event log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunEvent {
    pub seq: u64,
    pub at: String,
    pub kind: RunEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The durable run resource.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunRecord {
    pub contract_version: u32,
    pub id: String,
    pub task_id: String,
    pub key: String,
    /// The pinned definition's canonical digest — the revision every
    /// operation of the run is scoped to.
    pub definition_digest: String,
    /// The pinned definition, exactly as validated.
    pub definition: WorkflowDefinition,
    /// `sha256:` digest of the request minus `contractVersion`: same key and
    /// same digest is a replay, a different digest a conflict.
    pub request_digest: String,
    pub status: WorkflowRunStatus,
    pub revision: u64,
    #[serde(default)]
    pub input: Value,
    /// The agent the run's `session` nodes launch when a node names no tier
    /// ([`StartWorkflowRunRequest::agent`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Present ONLY when the run succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// Why the run failed or was cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ContractError>,
    /// Why the run is blocked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<RunBlocker>,
    /// The runs this one is nested under, outermost first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lineage: Vec<RunLineageEntry>,
    /// 1 for a run nested under nothing; one more than its parent otherwise.
    pub depth: u32,
    #[serde(default)]
    pub rounds: Vec<RoundRecord>,
    #[serde(default)]
    pub budgets: RunBudgets,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion: Option<CompletionEvidence>,
    #[serde(default)]
    pub events: Vec<RunEvent>,
    pub created_by: OperationCaller,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
}

/// One materialized node instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NodeInstanceRecord {
    pub id: String,
    pub run_id: String,
    /// The logical node id in the definition (`$gate` for a command gate).
    pub node_id: String,
    /// The node kind (`session`, `sequence`, …, or `gate`).
    pub kind: String,
    /// A readable form of the instance's identity ([`instance_path`]).
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<InstanceFrame>,
    /// The control instance this one runs inside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub round: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_key: Option<String>,
    /// Executions its operation started.
    pub attempt: u32,
    pub status: NodeInstanceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The evaluated input bindings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// Present ONLY when the instance succeeded with a result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ContractError>,
    /// A control instance's recorded decision (the branch a condition took,
    /// the items of a for-each, a repeat's iterations and convergence, a
    /// join's outcome).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Value>,
    /// A repeat iteration's carried state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
}

/// The graph schema version a run's node instances are a projection of: the
/// task graph scheduler's versioned node union (version 1 is the legacy,
/// session-only graph `putGraph` accepts and `readGraph` returns). Every
/// projection of a run's instances declares it.
pub const WORKFLOW_RUN_GRAPH_SCHEMA_VERSION: u32 = 2;

/// `GET /api/v1/tasks/{taskId}/workflow-runs/{runId}` (and the `wait`
/// route): the run and every node instance it materialized.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunView {
    /// [`WORKFLOW_RUN_GRAPH_SCHEMA_VERSION`].
    pub graph_schema_version: u32,
    pub run: WorkflowRunRecord,
    /// In materialization order.
    pub nodes: Vec<NodeInstanceRecord>,
}

/// The start response: the run as recorded plus what this call did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StartWorkflowRunResponse {
    pub disposition: OperationDisposition,
    /// [`WORKFLOW_RUN_GRAPH_SCHEMA_VERSION`].
    pub graph_schema_version: u32,
    pub run: WorkflowRunRecord,
    pub nodes: Vec<NodeInstanceRecord>,
}

/// `GET /api/v1/tasks/{taskId}/workflow-runs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunList {
    pub runs: Vec<WorkflowRunRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn run_ids_are_stable_and_distinct_per_task_and_key() {
        let a = workflow_run_id("task-1", "nightly");
        assert_eq!(a, workflow_run_id("task-1", "nightly"));
        assert!(is_workflow_run_id(&a), "{a}");
        assert_ne!(a, workflow_run_id("task-2", "nightly"));
        assert_ne!(a, workflow_run_id("task-1", "nightly2"));
        // Length-prefixed parts: no split of the same bytes collides.
        assert_ne!(
            workflow_run_id("task-1n", "ightly"),
            workflow_run_id("task-1", "nightly")
        );
        assert!(!is_workflow_run_id("run_xyz"));
        assert!(!is_workflow_run_id("op_0123456789abcdef0123456789abcdef"));
    }

    #[test]
    fn instance_ids_depend_on_node_and_frames() {
        let run = workflow_run_id("t", "k");
        let iter = |n| InstanceFrame::Iteration {
            node: "promote".into(),
            iteration: n,
        };
        let one = node_instance_id(&run, "campaign", &[iter(1)]);
        assert_eq!(one, node_instance_id(&run, "campaign", &[iter(1)]));
        assert_ne!(one, node_instance_id(&run, "campaign", &[iter(2)]));
        assert_ne!(one, node_instance_id(&run, "campaign", &[]));
        let item = |key: &str| InstanceFrame::Item {
            node: "each".into(),
            key: key.into(),
        };
        assert_ne!(
            node_instance_id(&run, "x", &[item("a"), item("b")]),
            node_instance_id(&run, "x", &[item("b"), item("a")])
        );
        assert!(one.starts_with("ni_") && one.len() == 35);
        assert_eq!(
            instance_path("check", &[iter(2), item("api")]),
            "promote[2]/each{api}/check"
        );
    }

    #[test]
    fn frames_serialize_tagged_by_loop() {
        let frame = InstanceFrame::Item {
            node: "each".into(),
            key: "a".into(),
        };
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            json!({"loop": "item", "node": "each", "key": "a"})
        );
        let back: InstanceFrame =
            serde_json::from_value(json!({"loop": "iteration", "node": "r", "iteration": 3}))
                .unwrap();
        assert_eq!(
            back,
            InstanceFrame::Iteration {
                node: "r".into(),
                iteration: 3
            }
        );
    }

    #[test]
    fn statuses_round_trip_their_wire_spelling() {
        for status in [
            WorkflowRunStatus::Running,
            WorkflowRunStatus::Blocked,
            WorkflowRunStatus::Succeeded,
            WorkflowRunStatus::Failed,
            WorkflowRunStatus::Cancelled,
        ] {
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                json!(status.as_str())
            );
            assert_eq!(WorkflowRunStatus::parse(status.as_str()), Some(status));
        }
        assert!(WorkflowRunStatus::Blocked.is_settled());
        assert!(!WorkflowRunStatus::Blocked.is_terminal());
        assert!(NodeInstanceStatus::Skipped.is_terminal());
        assert!(!NodeInstanceStatus::Deferred.is_terminal());
    }

    #[test]
    fn the_start_request_refuses_unknown_fields() {
        let error = serde_json::from_value::<StartWorkflowRunRequest>(json!({
            "contractVersion": 1, "key": "k", "definition": {}, "executor": "x"
        }))
        .unwrap_err();
        assert!(error.to_string().contains("executor"), "{error}");
        assert!(negotiate_workflow_run_version(1).is_ok());
        assert_eq!(
            negotiate_workflow_run_version(2).unwrap_err().error,
            ContractErrorCode::UnsupportedContractVersion
        );
    }
}
