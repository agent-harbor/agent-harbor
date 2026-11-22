// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable graph lowering and execution — `specs/Graph-Workflows.md`
//! §"Lowering and durable execution", milestone GW4.
//!
//! A workflow RUN executes one pinned [`WorkflowDefinition`] on a task. It is
//! scheduled by the task graph's scheduler ([`crate::task_graph`]), the one
//! that schedules a Manager's `putGraph` rounds: a run LOWERS its definition
//! into a document of that scheduler's versioned node union (graph schema
//! version 2, [`task_graph::EXTENDED_GRAPH_SCHEMA_VERSION`]) and lets
//! [`task_graph::reconcile_with`] decide everything a schedule decides —
//! which node is ready, how a join resolves, what is no longer needed and is
//! cancelled, how many operations are in flight, what is owed to the
//! operations. This module is the thin layer above it: it materializes
//! acyclic ROUNDS into the document, renders what admitting a node means
//! (its operation request, a router's decision), and keeps the run-level
//! records the scheduler has no notion of — rounds of structured loops,
//! budgets, the nested-workflow depth, completion gates and the run record.
//!
//! ## Lowering
//!
//! Every node instance is one scheduler node, identified by
//! [`node_instance_id`] (run, logical node, loop frames):
//!
//! - an operation node (`session`, `script`, `workflow`, `action`, `wait`)
//!   is an [`ExtendedKind::Operation`] node: admitted by recording its
//!   derived operation id, settled by what that operation reports;
//! - a **sequence** chains its steps (`dependsOn` the previous step) under an
//!   `all` join of every step — the sequence's instance;
//! - a **condition** is a ROUTER (`<id>$test`) that evaluates the test, the
//!   branches GUARDED by its decision (the branch not taken is skipped, never
//!   run), and an `all` join over the router and both branches;
//! - a **parallel** is its branches under its own `all`/`any`/`quorum` join;
//! - a **for-each** is a router (`<id>$items`) recording its items (stable
//!   keys and values) and a join held open (`expanding`) until the run
//!   materializes one body per item; an item's body depends on the item
//!   `maxConcurrency` places before it, so at most that many are in flight;
//! - a **repeat-until** is a router (`<id>$init`) fixing the carried state
//!   and a join held open while the run materializes each iteration as a new
//!   ROUND: the iteration's body, then a router (`<id>$until`) deciding the
//!   predicate and the next carried state. Iteration is a new round, never a
//!   cycle; completed rounds and their evidence are never touched again.
//!
//! The document is acyclic by construction: a node only ever depends on
//! nodes that existed before it.
//!
//! ## Budgets and gates
//!
//! The definition's `policies.resources` are enforced at admission and
//! execution: `maxConcurrency` is the scheduler's in-flight limit (blocked
//! and deferred operations count — each can resume), `maxIterations` spans
//! every repeat of the run, and `maxDurationSeconds` and `maxCostTokens`
//! (spend measured from the run's sessions, checked before every session is
//! admitted and on every step while work runs) FREEZE the run when they run
//! out: the scheduler admits and decides nothing more, unfinished work is
//! blocked, and the run never converges. An unknown condition blocks — it
//! never selects the false branch. When the body completes, the completion
//! policy decides: an output predicate, the built-in `review` gate (the
//! scheduler's own review count over the final reviewed round:
//! [`task_graph::count_reviews`]), or a command gate, which runs as one more
//! operation node of the document.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ah_domain_types::convergence::MIN_CLEAN_INDEPENDENT_REVIEWERS;
use ah_domain_types::executor_features::RequiredFeature;
use ah_local_db::{NodeInstanceRow, WorkflowRunRow};
use ah_rest_api_contract::workflow::{
    BudgetShortfall, CompletionPolicy, ContractError, ContractErrorCode, CreateOperationRequest,
    Expression, IntegrationOperationRequest, JoinPolicy, OPERATIONS_CONTRACT_VERSION,
    OperationKind, OperationScope, OperationStatus, ScriptAsset, ScriptInterpreter,
    ScriptOperationRequest, SessionOperationRequest, SessionPrompt, WaitCondition,
    WaitOperationRequest, WaitUntil, WorkflowDefinition, WorkflowNode, WorkflowOperationRequest,
    is_identifier, operation_id,
};
use ah_rest_api_contract::workflow_run::{
    CompletionEvidence, InstanceFrame, NodeInstanceRecord, NodeInstanceStatus, REVIEW_GATE,
    ReviewGateEvidence, RoundRecord, RunBlocker, RunEvent, RunEventKind, UncountedReviewerEvidence,
    WorkflowRunRecord, WorkflowRunStatus, instance_path, node_instance_id,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::task_graph::{
    self, Binding, ExtendedKind, GraphDocument, GraphNode, Guard, NodeBinder, NodeState,
    NodeStatus, Observations, OwedEffects,
};

/// The store document version of runs and instances this build writes.
pub const STORE_VERSION: u32 = 1;
/// The most runs one task may hold.
pub const MAX_RUNS_PER_TASK: usize = 256;
/// The most node instances (scheduler nodes) one run may materialize. Every
/// instance of an operation node is also an operation of the task, so the
/// task's own operation limit applies as well.
pub const MAX_INSTANCES_PER_RUN: usize = 2048;
/// The most items one for-each may iterate.
pub const MAX_FOR_EACH_ITEMS: usize = 1024;
/// The most events a run's log keeps (the oldest are dropped).
pub const MAX_RUN_EVENTS: usize = 512;
/// The logical node id of a command gate's instance. Node ids of a
/// definition cannot start with `$`, so it never collides with one.
pub const GATE_NODE_ID: &str = "$gate";
/// The instance kind of a command gate.
pub const GATE_KIND: &str = "gate";
/// The instance kind of a router: the part of a condition, for-each or
/// repeat that decides (a test, the items, the carried state, `until`).
pub const ROUTER_KIND: &str = "router";
/// What a command gate's program must answer.
pub fn gate_output_schema() -> Value {
    json!({
        "type": "object",
        "required": ["passed"],
        "properties": {
            "passed": {"type": "boolean"},
            "detail": {"type": "string"}
        }
    })
}

/// The role of a reviewer session node — the nodes the `review` gate counts.
pub const REVIEWER_ROLE: &str = "reviewer";

/// How many lowering passes one step takes at most: each pass after the
/// first follows a round the previous one materialized or a decision it
/// took. A run whose next pass is still owed continues on its next step.
const MAX_STEP_PASSES: usize = 64;

// ---------------------------------------------------------------------------
// Stored state
// ---------------------------------------------------------------------------

/// A run's server-only control state, stored beside its record and never on
/// the wire.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunControl {
    /// The next event sequence number; sequence numbers never repeat even
    /// though the log is bounded.
    #[serde(default)]
    pub next_event_seq: u64,
    /// The next round number (round 0 is the run's first materialization).
    #[serde(default)]
    pub next_round: u32,
    /// The next materialization sequence number: the order instances were
    /// materialized in, which is the order of the scheduler's document.
    #[serde(default)]
    pub next_seq: u64,
    /// A cancel the run's lifecycle recorded, by role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_requested_by: Option<String>,
    /// The terminal outcome the run decided, held until every operation it
    /// still has in flight is settled (cancelled ones included). A run never
    /// reports a terminal status while an operation of it can still act.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<PendingOutcome>,
    /// A run-wide budget that ran out (time or tokens). From then on the
    /// scheduler admits and decides nothing: in-flight operations only
    /// report, unfinished obligations stay blocked and nothing converges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen: Option<RunBlocker>,
}

/// A decided terminal outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum PendingOutcome {
    Succeeded {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Value>,
    },
    Failed {
        error: ContractError,
    },
    Cancelled {
        error: ContractError,
    },
}

/// One stored run: the pinned definition and assets (immutable columns),
/// the record and the control state (the document), and the revision this
/// copy was read at.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredRun {
    pub definition: WorkflowDefinition,
    /// The pinned asset bundle: path → UTF-8 bytes.
    pub assets: BTreeMap<String, String>,
    pub record: WorkflowRunRecord,
    pub control: RunControl,
    /// The revision this copy was read at; `None` for a run not yet recorded.
    pub stored_revision: Option<u64>,
}

/// The document a run row stores: its record minus the definition (a column
/// of its own), and its control state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunDocument {
    store_version: u32,
    record: Value,
    control: RunControl,
}

impl StoredRun {
    /// A run about to be recorded: `running`, at revision 1, nothing
    /// materialized yet (its first step materializes round 0).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        task_id: &str,
        key: &str,
        definition: WorkflowDefinition,
        definition_digest: String,
        request_digest: String,
        assets: BTreeMap<String, String>,
        input: Value,
        agent: Option<String>,
        lineage: Vec<ah_rest_api_contract::workflow_run::RunLineageEntry>,
        created_by: ah_rest_api_contract::workflow::OperationCaller,
        now: &str,
    ) -> Self {
        let resources = &definition.policies.resources;
        let budgets = ah_rest_api_contract::workflow_run::RunBudgets {
            max_iterations: resources.max_iterations,
            max_concurrency: resources.max_concurrency,
            max_cost_tokens: resources.max_cost_tokens,
            ..Default::default()
        };
        let depth = u32::try_from(lineage.len() + 1).unwrap_or(u32::MAX);
        let record = WorkflowRunRecord {
            contract_version: ah_rest_api_contract::workflow_run::WORKFLOW_RUN_CONTRACT_VERSION,
            id: ah_rest_api_contract::workflow_run::workflow_run_id(task_id, key),
            task_id: task_id.to_string(),
            key: key.to_string(),
            definition_digest,
            definition: definition.clone(),
            request_digest,
            status: WorkflowRunStatus::Running,
            revision: 1,
            input,
            agent,
            output: None,
            error: None,
            blockers: Vec::new(),
            lineage,
            depth,
            rounds: Vec::new(),
            budgets,
            completion: None,
            events: Vec::new(),
            created_by,
            created_at: now.to_string(),
            updated_at: now.to_string(),
            settled_at: None,
        };
        Self {
            definition,
            assets,
            record,
            control: RunControl::default(),
            stored_revision: None,
        }
    }

    /// The `workflow_runs` row for this run.
    pub fn to_row(&self) -> Result<WorkflowRunRow, String> {
        let mut record = serde_json::to_value(&self.record)
            .map_err(|err| format!("serialize run {}: {err}", self.record.id))?;
        if let Some(object) = record.as_object_mut() {
            object.remove("definition");
        }
        let document = serde_json::to_string(&RunDocument {
            store_version: STORE_VERSION,
            record,
            control: self.control.clone(),
        })
        .map_err(|err| format!("serialize run {}: {err}", self.record.id))?;
        let definition = self
            .definition
            .canonical_json()
            .map_err(|err| format!("serialize run {} definition: {err}", self.record.id))?;
        let assets = serde_json::to_string(&self.assets)
            .map_err(|err| format!("serialize run {} assets: {err}", self.record.id))?;
        Ok(WorkflowRunRow {
            task_id: self.record.task_id.clone(),
            run_id: self.record.id.clone(),
            key: self.record.key.clone(),
            definition_digest: self.record.definition_digest.clone(),
            request_digest: self.record.request_digest.clone(),
            status: self.record.status.to_string(),
            revision: i64::try_from(self.record.revision)
                .map_err(|_| format!("run {} revision is out of range", self.record.id))?,
            depth: i64::from(self.record.depth),
            parent_run_id: self.record.lineage.last().map(|entry| entry.run_id.clone()),
            definition,
            assets,
            document,
            created_at: self.record.created_at.clone(),
            updated_at: self.record.updated_at.clone(),
        })
    }

    /// Read a `workflow_runs` row back. The columns duplicated out of the
    /// document must agree with it, and the definition column must still hash
    /// to the digest it was pinned under: a row that disagrees with itself
    /// was not written by [`Self::to_row`], and running it could run a
    /// definition nobody admitted.
    pub fn from_row(row: WorkflowRunRow) -> Result<Self, String> {
        let document: RunDocument = serde_json::from_str(&row.document)
            .map_err(|err| format!("stored run {} is unreadable: {err}", row.run_id))?;
        if document.store_version != STORE_VERSION {
            return Err(format!(
                "stored run {} has store version {}, which this build cannot read",
                row.run_id, document.store_version
            ));
        }
        let definition_value: Value = serde_json::from_str(&row.definition)
            .map_err(|err| format!("stored run {} definition is unreadable: {err}", row.run_id))?;
        let definition: WorkflowDefinition = serde_json::from_value(definition_value.clone())
            .map_err(|err| format!("stored run {} definition is unreadable: {err}", row.run_id))?;
        let digest = definition
            .digest()
            .map_err(|err| format!("stored run {} definition: {err}", row.run_id))?;
        if digest != row.definition_digest {
            return Err(format!(
                "stored run {} definition hashes to {digest}, not its pinned {}",
                row.run_id, row.definition_digest
            ));
        }
        let mut record = document.record;
        if let Some(object) = record.as_object_mut() {
            object.insert("definition".to_string(), definition_value);
        }
        let record: WorkflowRunRecord = serde_json::from_value(record)
            .map_err(|err| format!("stored run {} record is unreadable: {err}", row.run_id))?;
        let assets: BTreeMap<String, String> = serde_json::from_str(&row.assets)
            .map_err(|err| format!("stored run {} assets are unreadable: {err}", row.run_id))?;
        let consistent = record.id == row.run_id
            && record.task_id == row.task_id
            && record.key == row.key
            && record.definition_digest == row.definition_digest
            && i64::try_from(record.revision).ok() == Some(row.revision)
            && record.status.to_string() == row.status;
        if !consistent {
            return Err(format!(
                "stored run {} disagrees with its own row (revision {}, status {})",
                row.run_id, row.revision, row.status
            ));
        }
        Ok(Self {
            definition,
            assets,
            stored_revision: Some(record.revision),
            record,
            control: document.control,
        })
    }

    /// The run's ETag: its id and revision.
    pub fn etag(&self) -> String {
        format!("\"{}-r{}\"", self.record.id, self.record.revision)
    }
}

/// Which part of a control node an auxiliary router is: its identity is the
/// control node's id with this suffix (`check$test`) — a definition's node
/// ids cannot contain `$`, so it never collides with one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RouterPart {
    /// A condition's test.
    Test,
    /// A for-each's items.
    Items,
    /// A repeat's initial carried state.
    Init,
    /// A repeat iteration's `until` and next carried state.
    Until,
}

impl RouterPart {
    fn suffix(self) -> &'static str {
        match self {
            Self::Test => "$test",
            Self::Items => "$items",
            Self::Init => "$init",
            Self::Until => "$until",
        }
    }
}

/// What the run layer records about an instance beyond the scheduler's own
/// node and state: where it sits in the definition and in the run's rounds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceMeta {
    pub run_id: String,
    /// The logical node id in the definition (`$gate` for a command gate);
    /// for a router, the control node it decides for.
    pub node_id: String,
    /// The wire kind (`session`, `sequence`, …, `router`, `gate`).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<RouterPart>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<InstanceFrame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub round: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_key: Option<String>,
    /// Materialization order.
    pub seq: u64,
    /// An operation node's evaluated input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// A repeat's iterations, carried state and `until` decisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<RepeatDecision>,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
}

/// An instance's server-only control state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceControl {
    /// The operation request the instance was admitted with: what every
    /// re-creation after a crash sends again, byte for byte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<CreateOperationRequest>,
}

/// One stored instance: the scheduler's node and its state, and the run's
/// record of where the instance sits.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredInstance {
    pub node: GraphNode,
    pub state: NodeState,
    pub meta: InstanceMeta,
    pub control: InstanceControl,
    /// The revision this copy was read at; `None` for an instance this step
    /// materialized.
    pub stored_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceDocument {
    store_version: u32,
    /// The graph schema version of `node` and `state`.
    graph_schema_version: u32,
    node: GraphNode,
    state: NodeState,
    meta: InstanceMeta,
    control: InstanceControl,
}

/// The wire status of a scheduler state.
fn wire_status(state: &NodeState) -> NodeInstanceStatus {
    match state.status {
        NodeStatus::Pending => NodeInstanceStatus::Pending,
        NodeStatus::Running => NodeInstanceStatus::Running,
        NodeStatus::Succeeded => NodeInstanceStatus::Succeeded,
        NodeStatus::Failed => NodeInstanceStatus::Failed,
        NodeStatus::Skipped => NodeInstanceStatus::Skipped,
        NodeStatus::Cancelled => NodeInstanceStatus::Cancelled,
        NodeStatus::Deferred => NodeInstanceStatus::Deferred,
        NodeStatus::Blocked if state.operation_status == Some(OperationStatus::Deferred) => {
            NodeInstanceStatus::Deferred
        }
        NodeStatus::Blocked => NodeInstanceStatus::Blocked,
    }
}

impl StoredInstance {
    /// The instance as the wire serves it — the run's extended projection of
    /// its scheduler node.
    pub fn record(&self) -> NodeInstanceRecord {
        let decision = match &self.meta.repeat {
            Some(repeat) => serde_json::to_value(repeat).ok(),
            None => self.state.decision.clone(),
        };
        NodeInstanceRecord {
            id: self.node.id.clone(),
            run_id: self.meta.run_id.clone(),
            node_id: self.meta.node_id.clone(),
            kind: self.meta.kind.clone(),
            path: self.meta.path.clone(),
            frames: self.meta.frames.clone(),
            parent_id: self.meta.parent_id.clone(),
            round: self.meta.round,
            iteration: self.meta.iteration,
            item_key: self.meta.item_key.clone(),
            attempt: self.state.attempts,
            status: wire_status(&self.state),
            operation_id: self.state.operation_id.clone(),
            session_id: self.state.session_id.clone(),
            input: self.meta.input.clone(),
            result: self.state.result.clone(),
            error: self.state.error.clone(),
            decision,
            state: self
                .meta
                .repeat
                .as_ref()
                .and_then(|repeat| repeat.history.last().map(|entry| entry.state.clone())),
            revision: self.meta.revision,
            created_at: self.meta.created_at.clone(),
            updated_at: self.meta.updated_at.clone(),
            settled_at: self.meta.settled_at.clone(),
        }
    }

    pub fn to_row(&self, task_id: &str) -> Result<NodeInstanceRow, String> {
        let document = serde_json::to_string(&InstanceDocument {
            store_version: STORE_VERSION,
            graph_schema_version: task_graph::EXTENDED_GRAPH_SCHEMA_VERSION,
            node: self.node.clone(),
            state: self.state.clone(),
            meta: self.meta.clone(),
            control: self.control.clone(),
        })
        .map_err(|err| format!("serialize instance {}: {err}", self.node.id))?;
        Ok(NodeInstanceRow {
            task_id: task_id.to_string(),
            run_id: self.meta.run_id.clone(),
            instance_id: self.node.id.clone(),
            node_id: self.meta.node_id.clone(),
            kind: self.meta.kind.clone(),
            parent_instance_id: self.meta.parent_id.clone(),
            round: i64::from(self.meta.round),
            status: wire_status(&self.state).to_string(),
            operation_id: self.state.operation_id.clone(),
            revision: i64::try_from(self.meta.revision)
                .map_err(|_| format!("instance {} revision is out of range", self.node.id))?,
            document,
            created_at: self.meta.created_at.clone(),
            updated_at: self.meta.updated_at.clone(),
        })
    }

    pub fn from_row(row: NodeInstanceRow) -> Result<Self, String> {
        let document: InstanceDocument = serde_json::from_str(&row.document)
            .map_err(|err| format!("stored instance {} is unreadable: {err}", row.instance_id))?;
        if document.store_version != STORE_VERSION
            || document.graph_schema_version != task_graph::EXTENDED_GRAPH_SCHEMA_VERSION
        {
            return Err(format!(
                "stored instance {} has store version {} (graph schema {}), which this build \
                 cannot read",
                row.instance_id, document.store_version, document.graph_schema_version
            ));
        }
        let consistent = document.node.id == row.instance_id
            && document.state.id == row.instance_id
            && document.node.extended.is_some()
            && document.meta.run_id == row.run_id
            && document.meta.node_id == row.node_id
            && wire_status(&document.state).to_string() == row.status
            && document.state.operation_id == row.operation_id
            && i64::try_from(document.meta.revision).ok() == Some(row.revision);
        if !consistent {
            return Err(format!(
                "stored instance {} disagrees with its own row",
                row.instance_id
            ));
        }
        Ok(Self {
            stored_revision: Some(document.meta.revision),
            node: document.node,
            state: document.state,
            meta: document.meta,
            control: document.control,
        })
    }
}

// ---------------------------------------------------------------------------
// The step's inputs and outputs
// ---------------------------------------------------------------------------

/// What one of the run's operations has got to.
pub type OperationView = task_graph::ObservedOperation;

/// What a committed step owes the run's operations (the scheduler's
/// [`OwedEffects`]): instances whose operation must exist (`ensure`),
/// operations to cancel (`cancel`), and instances whose operation must end
/// up cancelled whether or not it was ever created (`preempt`).
pub type StepEffects = OwedEffects;

/// Everything one step reads besides the run and its instances.
#[derive(Debug, Clone)]
pub struct StepEnv<'a> {
    pub now: chrono::DateTime<chrono::Utc>,
    /// The run's operations (every operation of the task scoped to the run),
    /// by id.
    pub operations: &'a HashMap<String, OperationView>,
    /// Instances whose operation the last attempt to create refused, with
    /// the refusal.
    pub refusals: &'a HashMap<String, ContractError>,
    /// Model tokens the run's sessions have spent (or, while live, reserved),
    /// when the definition sets `maxCostTokens`.
    pub cost_tokens_used: Option<f64>,
}

/// What one step did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StepOutcome {
    /// The run or an instance changed: the step must be committed.
    pub changed: bool,
    pub effects: StepEffects,
}

// ---------------------------------------------------------------------------
// Admission
// ---------------------------------------------------------------------------

/// The operation kind a node runs as, if it runs as one this contract can
/// execute at all. `observe` runs as `observation`, which no server executes
/// yet; `extension` runs as nothing this build implements.
fn node_operation_kind(node: &WorkflowNode) -> Option<Option<OperationKind>> {
    match node {
        WorkflowNode::Session { .. } => Some(Some(OperationKind::Session)),
        WorkflowNode::Script { .. } => Some(Some(OperationKind::Script)),
        WorkflowNode::Workflow { .. } => Some(Some(OperationKind::Workflow)),
        WorkflowNode::Action { .. } => Some(Some(OperationKind::Integration)),
        WorkflowNode::Observe { .. } => Some(Some(OperationKind::Observation)),
        WorkflowNode::Wait { .. } => Some(Some(OperationKind::Wait)),
        WorkflowNode::Extension { .. } => Some(None),
        _ => None,
    }
}

/// Every node with the JSON field path that names it in the definition.
fn nodes_with_fields(definition: &WorkflowDefinition) -> Vec<(&WorkflowNode, String)> {
    let mut out = Vec::new();
    let mut stack = vec![(&definition.body, "body".to_string())];
    while let Some((node, field)) = stack.pop() {
        let children: Vec<(&WorkflowNode, String)> = match node {
            WorkflowNode::Sequence { steps, .. } => steps
                .iter()
                .enumerate()
                .map(|(i, step)| (step, format!("{field}.steps[{i}]")))
                .collect(),
            WorkflowNode::Condition {
                when_true,
                when_false,
                ..
            } => when_true
                .iter()
                .map(|node| (node.as_ref(), format!("{field}.whenTrue")))
                .chain(when_false.iter().map(|node| (node.as_ref(), format!("{field}.whenFalse"))))
                .collect(),
            WorkflowNode::Parallel { branches, .. } => branches
                .iter()
                .enumerate()
                .map(|(i, branch)| (branch, format!("{field}.branches[{i}]")))
                .collect(),
            WorkflowNode::ForEach { body, .. } | WorkflowNode::RepeatUntil { body, .. } => {
                vec![(body.as_ref(), format!("{field}.body"))]
            }
            _ => Vec::new(),
        };
        out.push((node, field));
        stack.extend(children.into_iter().rev());
    }
    out
}

/// The checks a definition must pass before a run of it is recorded, beyond
/// the validator's (which the caller has already applied):
///
/// - every node kind runs as an operation kind this server can execute for
///   the task now (`executable`) — `observe` and `extension` nodes are refused
///   because no server executes observations yet and no extension is
///   implemented; an `action` on a server that performs no integrations, a
///   `script` or `workflow` where no executor can run operation programs;
/// - a command gate other than the built-in `review` runs as a registered
///   workflow command, so it needs `workflow` operations;
/// - **isolation**: parallelism does not imply filesystem independence. Two
///   nodes that run in the task's workspace and may run at the same time — in
///   different branches of a parallel, or in a for-each body with more than
///   one item in flight — are refused unless the run is serial
///   (`maxConcurrency: 1`), the for-each declares itself serial, or (for
///   sessions) the task's sessions each work in an isolated copy.
///   Scripts and registered commands always run in the task's workspace.
pub fn admission_check(
    definition: &WorkflowDefinition,
    executable: &[OperationKind],
    sessions_isolated: bool,
) -> Result<(), ContractError> {
    for (node, field) in nodes_with_fields(definition) {
        let Some(kind) = node_operation_kind(node) else {
            continue;
        };
        match kind {
            Some(kind) if executable.contains(&kind) => {}
            Some(kind) => {
                return Err(ContractError::new(
                    ContractErrorCode::UnsupportedOperationKind,
                    format!(
                        "node '{}' runs as a '{kind}' operation, which this server cannot execute \
                         for this task; check contracts.operations.kinds in GET /sdk",
                        node.id()
                    ),
                )
                .with_field(format!("{field}.kind"))
                .with_node(node.id())
                .with_supported(
                    executable.iter().map(|kind| kind.as_str().to_string()).collect(),
                ));
            }
            None => {
                let WorkflowNode::Extension {
                    extension, version, ..
                } = node
                else {
                    continue;
                };
                return Err(ContractError::new(
                    ContractErrorCode::UnsupportedOperationKind,
                    format!(
                        "node '{}' is extension '{extension}' version {version}, which this \
                         server does not implement; an unknown extension is preserved by editors \
                         but never executed",
                        node.id()
                    ),
                )
                .with_field(format!("{field}.extension"))
                .with_node(node.id()));
            }
        }
    }
    if let Some(CompletionPolicy::CommandGate { gate }) = &definition.policies.completion {
        if gate != REVIEW_GATE && !executable.contains(&OperationKind::Workflow) {
            return Err(ContractError::new(
                ContractErrorCode::UnsupportedOperationKind,
                format!(
                    "completion gate '{gate}' runs as a registered workflow command, and this \
                     server cannot execute 'workflow' operations for this task"
                ),
            )
            .with_field("policies.completion.gate"));
        }
    }
    check_isolation(definition, sessions_isolated)
}

/// Whether a node (or anything inside it) runs in the task's workspace.
fn writes_workspace(node: &WorkflowNode, sessions_isolated: bool) -> bool {
    match node {
        WorkflowNode::Script { .. } | WorkflowNode::Workflow { .. } => true,
        WorkflowNode::Session { .. } => !sessions_isolated,
        _ => node
            .children()
            .into_iter()
            .any(|child| writes_workspace(child, sessions_isolated)),
    }
}

fn check_isolation(
    definition: &WorkflowDefinition,
    sessions_isolated: bool,
) -> Result<(), ContractError> {
    let serial_run = definition.policies.resources.max_concurrency == Some(1);
    if serial_run {
        return Ok(());
    }
    for (node, field) in nodes_with_fields(definition) {
        match node {
            WorkflowNode::Parallel { id, branches, .. } => {
                let writers: Vec<&str> = branches
                    .iter()
                    .filter(|branch| writes_workspace(branch, sessions_isolated))
                    .map(WorkflowNode::id)
                    .collect();
                if writers.len() > 1 {
                    return Err(ContractError::new(
                        ContractErrorCode::PolicyViolation,
                        format!(
                            "branches {} of parallel '{id}' all run in the task's workspace and \
                             may run at the same time; parallelism does not make them \
                             independent. Declare the run serial (policies.resources.\
                             maxConcurrency: 1), or give the task's sessions isolated working \
                             copies",
                            writers.join(", ")
                        ),
                    )
                    .with_field(format!("{field}.branches"))
                    .with_node(id.clone()));
                }
            }
            WorkflowNode::ForEach {
                id,
                body,
                max_concurrency,
                ..
            } => {
                if max_concurrency.unwrap_or(u32::MAX) > 1
                    && writes_workspace(body, sessions_isolated)
                {
                    return Err(ContractError::new(
                        ContractErrorCode::PolicyViolation,
                        format!(
                            "the body of for-each '{id}' runs in the task's workspace and more \
                             than one item may run at the same time; declare maxConcurrency: 1, \
                             or give the task's sessions isolated working copies"
                        ),
                    )
                    .with_field(format!("{field}.maxConcurrency"))
                    .with_node(id.clone()));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Node index
// ---------------------------------------------------------------------------

/// What the run layer needs to know about each node of a definition.
struct NodeInfo<'d> {
    node: &'d WorkflowNode,
    /// Enclosing loop nodes (repeats and for-eachs), outermost first.
    loops: Vec<&'d str>,
}

fn index(definition: &WorkflowDefinition) -> HashMap<&str, NodeInfo<'_>> {
    let mut nodes = HashMap::new();
    let mut stack: Vec<(&WorkflowNode, Vec<&str>)> = vec![(&definition.body, Vec::new())];
    while let Some((node, loops)) = stack.pop() {
        let inner = match node {
            WorkflowNode::ForEach { id, .. } | WorkflowNode::RepeatUntil { id, .. } => {
                let mut inner = loops.clone();
                inner.push(id.as_str());
                inner
            }
            _ => loops.clone(),
        };
        for child in node.children() {
            stack.push((child, inner.clone()));
        }
        nodes.insert(node.id(), NodeInfo { node, loops });
    }
    nodes
}

/// The scheduler node id of `node_id` (or of one of its routers) in
/// `frames`.
fn instance_key(node_id: &str, router: Option<RouterPart>) -> String {
    match router {
        Some(part) => format!("{node_id}{}", part.suffix()),
        None => node_id.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Expressions (three-valued)
// ---------------------------------------------------------------------------

/// The value of an expression at run time: known, or UNKNOWN with the reason.
/// Unknown propagates (Kleene logic for `and`/`or`/`not`); a condition that
/// is unknown waits or blocks and never selects the false branch.
#[derive(Debug, Clone, PartialEq)]
pub enum Eval {
    Known(Value),
    Unknown(String),
}

impl Eval {
    #[cfg(test)]
    fn known(self) -> Result<Value, String> {
        match self {
            Self::Known(value) => Ok(value),
            Self::Unknown(why) => Err(why),
        }
    }
}

/// Follow `segments` into `value`: object keys, and numeric segments as
/// array indexes. `None` when the path names nothing.
fn follow<'v>(mut value: &'v Value, segments: &[&str]) -> Option<&'v Value> {
    for segment in segments {
        value = match value {
            Value::Object(map) => map.get(*segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(value)
}

/// JSON equality with numbers compared as the doubles they denote (`1` and
/// `1.0` are equal), recursively.
fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| json_equal(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, x)| b.get(key).is_some_and(|y| json_equal(x, y)))
        }
        _ => left == right,
    }
}

/// An item key as text: strings as themselves, numbers in their JSON form.
fn key_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// A repeat's decision record (held on its instance).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepeatDecision {
    pub iterations: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converged: Option<bool>,
    #[serde(default)]
    pub history: Vec<IterationRecord>,
}

/// One iteration of a repeat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IterationRecord {
    pub iteration: u32,
    pub round: u32,
    pub state: Value,
    /// The `until` decision after this iteration's body, once taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<bool>,
}

/// A for-each item, as its items router records it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForEachItem {
    key: String,
    value: Value,
}

/// Reads values for expressions: the run's input, node results (the
/// scheduler's states), loop variables (a for-each's items router) and
/// carried state (a repeat's routers).
struct Values<'a> {
    run_id: &'a str,
    input: &'a Value,
    nodes: &'a HashMap<&'a str, NodeInfo<'a>>,
    doc: &'a GraphDocument,
    metas: &'a BTreeMap<String, InstanceMeta>,
}

impl Values<'_> {
    fn id(&self, node_id: &str, router: Option<RouterPart>, frames: &[InstanceFrame]) -> String {
        node_instance_id(self.run_id, &instance_key(node_id, router), frames)
    }

    fn state(&self, id: &str) -> Option<&NodeState> {
        self.doc.node(id)
    }

    /// The decision of router `part` of `node_id` in `frames`, once taken.
    fn decision(
        &self,
        node_id: &str,
        part: RouterPart,
        frames: &[InstanceFrame],
    ) -> Option<&Value> {
        self.state(&self.id(node_id, Some(part), frames))
            .filter(|state| state.status == NodeStatus::Succeeded)
            .and_then(|state| state.decision.as_ref())
    }

    fn eval(&self, expression: &Expression, frames: &[InstanceFrame]) -> Eval {
        match expression {
            Expression::Literal { value } => Eval::Known(value.clone()),
            Expression::Ref { path } => match self.resolve(path, frames) {
                Ok(Some(value)) => Eval::Known(value),
                Ok(None) => Eval::Unknown(format!("'{path}' has no value")),
                Err(why) => Eval::Unknown(why),
            },
            Expression::Exists { path } => match self.resolve(path, frames) {
                Ok(value) => Eval::Known(Value::Bool(value.is_some())),
                Err(why) => Eval::Unknown(why),
            },
            Expression::Eq { left, right } | Expression::Ne { left, right } => {
                let (left, right) = match (self.eval(left, frames), self.eval(right, frames)) {
                    (Eval::Known(left), Eval::Known(right)) => (left, right),
                    (Eval::Unknown(why), _) | (_, Eval::Unknown(why)) => return Eval::Unknown(why),
                };
                let equal = json_equal(&left, &right);
                Eval::Known(Value::Bool(match expression {
                    Expression::Eq { .. } => equal,
                    _ => !equal,
                }))
            }
            Expression::Lt { left, right }
            | Expression::Le { left, right }
            | Expression::Gt { left, right }
            | Expression::Ge { left, right } => {
                let (left, right) = match (self.eval(left, frames), self.eval(right, frames)) {
                    (Eval::Known(left), Eval::Known(right)) => (left, right),
                    (Eval::Unknown(why), _) | (_, Eval::Unknown(why)) => return Eval::Unknown(why),
                };
                let ordering = match (&left, &right) {
                    (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
                    _ => match (left.as_f64(), right.as_f64()) {
                        (Some(a), Some(b)) => a.partial_cmp(&b),
                        _ => None,
                    },
                };
                let Some(ordering) = ordering else {
                    return Eval::Unknown(format!("{left} and {right} cannot be ordered"));
                };
                Eval::Known(Value::Bool(match expression {
                    Expression::Lt { .. } => ordering.is_lt(),
                    Expression::Le { .. } => ordering.is_le(),
                    Expression::Gt { .. } => ordering.is_gt(),
                    _ => ordering.is_ge(),
                }))
            }
            Expression::And { args } => {
                let mut unknown = None;
                for arg in args {
                    match self.eval(arg, frames) {
                        Eval::Known(Value::Bool(false)) => return Eval::Known(Value::Bool(false)),
                        Eval::Known(Value::Bool(true)) => {}
                        Eval::Known(other) => {
                            unknown.get_or_insert(format!("{other} is not a boolean"));
                        }
                        Eval::Unknown(why) => {
                            unknown.get_or_insert(why);
                        }
                    }
                }
                match unknown {
                    Some(why) => Eval::Unknown(why),
                    None => Eval::Known(Value::Bool(true)),
                }
            }
            Expression::Or { args } => {
                let mut unknown = None;
                for arg in args {
                    match self.eval(arg, frames) {
                        Eval::Known(Value::Bool(true)) => return Eval::Known(Value::Bool(true)),
                        Eval::Known(Value::Bool(false)) => {}
                        Eval::Known(other) => {
                            unknown.get_or_insert(format!("{other} is not a boolean"));
                        }
                        Eval::Unknown(why) => {
                            unknown.get_or_insert(why);
                        }
                    }
                }
                match unknown {
                    Some(why) => Eval::Unknown(why),
                    None => Eval::Known(Value::Bool(false)),
                }
            }
            Expression::Not { arg } => match self.eval(arg, frames) {
                Eval::Known(Value::Bool(value)) => Eval::Known(Value::Bool(!value)),
                Eval::Known(other) => Eval::Unknown(format!("{other} is not a boolean")),
                unknown => unknown,
            },
            Expression::Length { arg } => match self.eval(arg, frames) {
                Eval::Known(Value::Array(items)) => Eval::Known(json!(items.len())),
                Eval::Known(Value::String(text)) => Eval::Known(json!(text.chars().count())),
                Eval::Known(Value::Object(map)) => Eval::Known(json!(map.len())),
                Eval::Known(other) => Eval::Unknown(format!("{other} has no length")),
                unknown => unknown,
            },
        }
    }

    /// Resolve a reference path at `frames`: `Ok(Some)` its value, `Ok(None)`
    /// nothing there (a missing field, a node with no result yet), `Err` a
    /// reference that cannot be resolved here.
    fn resolve(&self, path: &str, frames: &[InstanceFrame]) -> Result<Option<Value>, String> {
        let segments: Vec<&str> = path.split('.').collect();
        let (root, rest) =
            segments.split_first().ok_or_else(|| "an empty reference".to_string())?;
        if *root == "input" {
            return Ok(follow(self.input, rest).cloned());
        }
        if *root == "state" {
            let (name, rest) = rest
                .split_first()
                .ok_or_else(|| "'state' needs a carried value's name".to_string())?;
            return self
                .state_value(name, frames)
                .map(|state| state.and_then(|state| follow(&state, rest).cloned()));
        }
        // A loop variable in scope, innermost first.
        for (depth, frame) in frames.iter().enumerate().rev() {
            let InstanceFrame::Item { node, key } = frame else {
                continue;
            };
            let Some(WorkflowNode::ForEach { binding, .. }) =
                self.nodes.get(node.as_str()).map(|info| info.node)
            else {
                continue;
            };
            if binding != root {
                continue;
            }
            let item = self
                .decision(node, RouterPart::Items, &frames[..depth])
                .and_then(|decision| decision.get("items"))
                .cloned()
                .and_then(|items| serde_json::from_value::<Vec<ForEachItem>>(items).ok())
                .and_then(|items| items.into_iter().find(|item| &item.key == key))
                .ok_or_else(|| format!("for-each '{node}' holds no item '{key}'"))?;
            return Ok(follow(&item.value, rest).cloned());
        }
        // A node's result.
        let Some(target) = self.resolve_instance(root, frames) else {
            return Err(format!("'{root}' has no instance where it is read"));
        };
        let Some(state) = self.state(&target) else {
            return Ok(None);
        };
        if state.status != NodeStatus::Succeeded {
            return Ok(None);
        }
        Ok(state.result.as_ref().and_then(|result| follow(result, rest)).cloned())
    }

    /// The instance of node `node_id` a reference from `frames` reads: every
    /// loop enclosing the node is bound by the reader's frame for that loop,
    /// or — for a repeat the reader is outside of — by the repeat's LAST
    /// iteration (a completed repeat's final round). A for-each the reader is
    /// outside of binds nothing: its items are not in scope there.
    fn resolve_instance(&self, node_id: &str, frames: &[InstanceFrame]) -> Option<String> {
        let info = self.nodes.get(node_id)?;
        let mut target: Vec<InstanceFrame> = Vec::with_capacity(info.loops.len());
        for loop_node in &info.loops {
            if let Some(frame) = frames.iter().find(|frame| frame.node() == *loop_node) {
                target.push(frame.clone());
                continue;
            }
            match self.nodes.get(loop_node).map(|info| info.node) {
                Some(WorkflowNode::RepeatUntil { .. }) => {
                    let owner = self.id(loop_node, None, &target);
                    let iterations = self
                        .metas
                        .get(&owner)
                        .and_then(|meta| meta.repeat.as_ref())
                        .map(|repeat| repeat.iterations)
                        .filter(|iterations| *iterations > 0)?;
                    target.push(InstanceFrame::Iteration {
                        node: loop_node.to_string(),
                        iteration: iterations,
                    });
                }
                _ => return None,
            }
        }
        Some(self.id(node_id, None, &target))
    }

    /// The carried value `name` of the innermost enclosing repeat that carries
    /// it, in the iteration `frames` names: iteration 1's state is what the
    /// repeat's `init` router fixed, iteration `k`'s what iteration `k - 1`'s
    /// `until` router computed.
    fn state_value(&self, name: &str, frames: &[InstanceFrame]) -> Result<Option<Value>, String> {
        for (depth, frame) in frames.iter().enumerate().rev() {
            let InstanceFrame::Iteration { node, iteration } = frame else {
                continue;
            };
            let Some(WorkflowNode::RepeatUntil { carried, .. }) =
                self.nodes.get(node.as_str()).map(|info| info.node)
            else {
                continue;
            };
            if !carried.iter().any(|value| value.name == name) {
                continue;
            }
            let owner_frames = &frames[..depth];
            let state = if *iteration <= 1 {
                self.decision(node, RouterPart::Init, owner_frames)
                    .and_then(|decision| decision.get("state"))
            } else {
                let mut previous = owner_frames.to_vec();
                previous.push(InstanceFrame::Iteration {
                    node: node.clone(),
                    iteration: iteration - 1,
                });
                self.decision(node, RouterPart::Until, &previous)
                    .and_then(|decision| decision.get("next"))
            };
            let state =
                state.ok_or_else(|| format!("repeat '{node}' has no iteration {iteration}"))?;
            return Ok(state.get(name).cloned());
        }
        Err(format!("no enclosing repeat carries '{name}'"))
    }
}

// ---------------------------------------------------------------------------
// The binder: what admitting a node means
// ---------------------------------------------------------------------------

/// Why an operation request could not be rendered.
enum BindError {
    /// It waits for something to become known.
    Blocked(ContractError),
    /// It can never run.
    Failed(ContractError),
}

/// The run's [`NodeBinder`]: renders an operation node's request (and its
/// derived operation id) and a router's decision, from the pinned definition
/// and what the document's nodes produced. It decides nothing about WHEN a
/// node runs — the scheduler does — except that the run's token budget may
/// refuse a session ([`Binding::Refused`]).
struct Binder<'a> {
    definition: &'a WorkflowDefinition,
    assets: &'a BTreeMap<String, String>,
    nodes: &'a HashMap<&'a str, NodeInfo<'a>>,
    metas: &'a BTreeMap<String, InstanceMeta>,
    record: &'a WorkflowRunRecord,
    env: &'a StepEnv<'a>,
    /// Tokens the sessions this step admitted are estimated at, so a second
    /// admission in the same step sees the first one's reservation.
    cost_admitted: f64,
    /// The requests of the operation nodes this pass admitted.
    requests: Vec<(String, CreateOperationRequest)>,
    /// The budget refusal that halted admission, if one did.
    refused: Option<RunBlocker>,
}

impl NodeBinder for Binder<'_> {
    fn bind(&mut self, document: &GraphDocument, node: &GraphNode) -> Binding {
        let Some(meta) = self.metas.get(&node.id) else {
            return Binding::Invalid(ContractError::new(
                ContractErrorCode::ExecutionFailed,
                format!("instance {} has no record", node.id),
            ));
        };
        let values = Values {
            run_id: &self.record.id,
            input: &self.record.input,
            nodes: self.nodes,
            doc: document,
            metas: self.metas,
        };
        if let Some(part) = meta.router {
            return self.decide(&values, meta, part);
        }
        let request = if meta.kind == GATE_KIND {
            match self.gate_request(&values, &node.id) {
                Ok(request) => request,
                Err(error) => return Binding::Invalid(error),
            }
        } else {
            let Some(definition_node) = self.nodes.get(meta.node_id.as_str()).map(|info| info.node)
            else {
                return Binding::Invalid(ContractError::new(
                    ContractErrorCode::ExecutionFailed,
                    format!(
                        "instance {} names node '{}', which the definition lacks",
                        node.id, meta.node_id
                    ),
                ));
            };
            match self.operation_request(&values, &node.id, definition_node, &meta.frames) {
                Ok(Some(request)) => request,
                Ok(None) => return Binding::NotYet,
                Err(BindError::Blocked(error)) => {
                    return Binding::Unknown(error.with_node(meta.node_id.clone()));
                }
                Err(BindError::Failed(error)) => {
                    return Binding::Invalid(error.with_node(meta.node_id.clone()));
                }
            }
        };
        if let CreateOperationRequest::Session(session) = &request {
            if let Some(refusal) = self.cost_refuses(
                &node.id,
                &meta.node_id,
                session.role.as_deref().unwrap_or(""),
            ) {
                return refusal;
            }
        }
        let operation = operation_id(&self.record.task_id, request.scope(), request.key());
        self.requests.push((node.id.clone(), request));
        Binding::Admit {
            operation_id: operation,
        }
    }
}

impl Binder<'_> {
    /// The run's token budget refuses a session of `role`: halt admission
    /// and freeze the run.
    fn cost_refuses(&mut self, id: &str, node_id: &str, role: &str) -> Option<Binding> {
        let max = self.definition.policies.resources.max_cost_tokens?;
        let used = self.env.cost_tokens_used.unwrap_or(0.0) + self.cost_admitted;
        let estimate = crate::budget::role_estimate_tokens(role);
        if used + estimate <= max as f64 {
            self.cost_admitted += estimate;
            return None;
        }
        let blocker = RunBlocker {
            code: ContractErrorCode::BudgetExhausted,
            detail: format!(
                "the run's maxCostTokens ({max}) cannot cover another '{role}' session: {used} \
                 tokens are spent or reserved and one is estimated at {estimate}"
            ),
            node_id: Some(node_id.to_string()),
            instance_id: Some(id.to_string()),
            budget: Some(BudgetShortfall {
                unit: "tokens".to_string(),
                remaining: Some((max as f64 - used).max(0.0)),
                reserved: 0.0,
                available: Some((max as f64 - used).max(0.0)),
                required: estimate,
            }),
        };
        let error = ContractError::new(ContractErrorCode::BudgetExhausted, blocker.detail.clone());
        self.refused = Some(blocker);
        Some(Binding::Refused(error))
    }

    /// A router's decision.
    fn decide(&self, values: &Values<'_>, meta: &InstanceMeta, part: RouterPart) -> Binding {
        let node_id = meta.node_id.as_str();
        let unknown = |detail: String| {
            Binding::Unknown(
                ContractError::new(ContractErrorCode::ConditionUnknown, detail).with_node(node_id),
            )
        };
        let invalid = |code: ContractErrorCode, detail: String| {
            Binding::Invalid(ContractError::new(code, detail).with_node(node_id))
        };
        let Some(control) = self.nodes.get(node_id).map(|info| info.node) else {
            return invalid(
                ContractErrorCode::ExecutionFailed,
                format!("router of '{node_id}' names a node the definition lacks"),
            );
        };
        let frames = meta.frames.as_slice();
        match (part, control) {
            (
                RouterPart::Test,
                WorkflowNode::Condition {
                    test,
                    when_true,
                    when_false,
                    ..
                },
            ) => match values.eval(test, frames) {
                Eval::Known(Value::Bool(selected)) => {
                    let branch = match (selected, when_true, when_false) {
                        (true, Some(node), _) | (false, _, Some(node)) => {
                            Value::String(node.id().to_string())
                        }
                        _ => Value::Null,
                    };
                    Binding::Decided(json!({"test": selected, "branch": branch}))
                }
                Eval::Known(other) => unknown(format!(
                    "the condition's test evaluated to {other}, which is neither true nor false; \
                     an unknown condition never selects the false branch"
                )),
                Eval::Unknown(why) => unknown(format!(
                    "the condition's test is unknown ({why}); an unknown condition waits or \
                     blocks and never selects the false branch"
                )),
            },
            (
                RouterPart::Items,
                WorkflowNode::ForEach {
                    items, item_key, ..
                },
            ) => {
                let list = match values.eval(items, frames) {
                    Eval::Known(Value::Array(list)) => list,
                    Eval::Known(other) => {
                        return invalid(
                            ContractErrorCode::InvalidOperation,
                            format!("the for-each's items evaluated to {other}, not an array"),
                        );
                    }
                    Eval::Unknown(why) => {
                        return unknown(format!("the for-each's items are unknown ({why})"));
                    }
                };
                if list.len() > MAX_FOR_EACH_ITEMS {
                    return invalid(
                        ContractErrorCode::PolicyViolation,
                        format!(
                            "the for-each's items hold {} entries; one for-each iterates at most \
                             {MAX_FOR_EACH_ITEMS}",
                            list.len()
                        ),
                    );
                }
                let segments: Vec<&str> = item_key.split('.').collect();
                let mut seen = BTreeSet::new();
                let mut entries = Vec::with_capacity(list.len());
                for (i, value) in list.into_iter().enumerate() {
                    let Some(key) = follow(&value, &segments).and_then(key_text) else {
                        return invalid(
                            ContractErrorCode::InvalidOperation,
                            format!(
                                "item {i} of the for-each has no string or number at its itemKey \
                                 '{item_key}'; every item needs a stable key"
                            ),
                        );
                    };
                    if !seen.insert(key.clone()) {
                        return invalid(
                            ContractErrorCode::InvalidOperation,
                            format!(
                                "two items of the for-each share the key '{key}'; item keys must \
                                 be unique"
                            ),
                        );
                    }
                    entries.push(ForEachItem { key, value });
                }
                Binding::Decided(json!({"items": entries}))
            }
            (RouterPart::Init, WorkflowNode::RepeatUntil { carried, .. }) => {
                let mut state = Map::new();
                for value in carried {
                    match values.eval(&value.initial, frames) {
                        Eval::Known(initial) => {
                            state.insert(value.name.clone(), initial);
                        }
                        Eval::Unknown(why) => {
                            return unknown(format!(
                                "the initial value of carried '{}' is unknown ({why})",
                                value.name
                            ));
                        }
                    }
                }
                Binding::Decided(json!({"state": state}))
            }
            (RouterPart::Until, WorkflowNode::RepeatUntil { until, carried, .. }) => {
                let iteration = meta.iteration.unwrap_or_default();
                match values.eval(until, frames) {
                    Eval::Known(Value::Bool(true)) => Binding::Decided(json!({"until": true})),
                    Eval::Known(Value::Bool(false)) => {
                        let mut next = Map::new();
                        for value in carried {
                            match values.eval(&value.next, frames) {
                                Eval::Known(computed) => {
                                    next.insert(value.name.clone(), computed);
                                }
                                Eval::Unknown(why) => {
                                    return unknown(format!(
                                        "the next value of carried '{}' is unknown after \
                                         iteration {iteration} ({why})",
                                        value.name
                                    ));
                                }
                            }
                        }
                        Binding::Decided(json!({"until": false, "next": next}))
                    }
                    Eval::Known(other) => unknown(format!(
                        "the repeat's until evaluated to {other} after iteration {iteration}, \
                         which is neither true nor false"
                    )),
                    Eval::Unknown(why) => unknown(format!(
                        "the repeat's until is unknown after iteration {iteration} ({why}); an \
                         unknown predicate never counts as convergence"
                    )),
                }
            }
            _ => invalid(
                ContractErrorCode::ExecutionFailed,
                format!("node '{node_id}' has no {part:?} router"),
            ),
        }
    }

    /// A command gate's operation: the registered workflow command the gate
    /// names, with the run's output as input.
    fn gate_request(
        &self,
        values: &Values<'_>,
        id: &str,
    ) -> Result<CreateOperationRequest, ContractError> {
        let Some(CompletionPolicy::CommandGate { gate }) = &self.definition.policies.completion
        else {
            return Err(ContractError::new(
                ContractErrorCode::ExecutionFailed,
                "the run has no command gate",
            ));
        };
        let output = match &self.definition.output {
            None => Value::Null,
            Some(expression) => match values.eval(expression, &[]) {
                Eval::Known(value) => value,
                Eval::Unknown(why) => {
                    return Err(ContractError::new(
                        ContractErrorCode::ConditionUnknown,
                        format!("the workflow's output is unknown ({why})"),
                    ));
                }
            },
        };
        Ok(CreateOperationRequest::Workflow(WorkflowOperationRequest {
            contract_version: OPERATIONS_CONTRACT_VERSION,
            key: format!("gate/{gate}/{id}"),
            scope: OperationScope {
                run_id: Some(self.record.id.clone()),
                definition_revision: Some(self.record.definition_digest.clone()),
            },
            command: gate.clone(),
            args: Vec::new(),
            input: Some(json!({
                "runId": self.record.id,
                "taskId": self.record.task_id,
                "definitionDigest": self.record.definition_digest,
                "output": output,
            })),
            input_schema: None,
            output_schema: Some(gate_output_schema()),
            requires: Vec::new(),
            timeout_seconds: None,
            parent_session_ids: Vec::new(),
        }))
    }

    /// The operation an admitted instance runs as. `Ok(None)`: not yet (a
    /// wait on a node whose operation does not exist yet).
    fn operation_request(
        &self,
        values: &Values<'_>,
        id: &str,
        node: &WorkflowNode,
        frames: &[InstanceFrame],
    ) -> Result<Option<CreateOperationRequest>, BindError> {
        let scope = OperationScope {
            run_id: Some(self.record.id.clone()),
            definition_revision: Some(self.record.definition_digest.clone()),
        };
        let key = format!("n/{}/{id}", node.id());
        let contract_version = OPERATIONS_CONTRACT_VERSION;
        Ok(Some(match node {
            WorkflowNode::Session {
                role,
                prompt,
                input,
                output_schema,
                requires,
                tier,
                ..
            } => CreateOperationRequest::Session(SessionOperationRequest {
                contract_version,
                key,
                scope,
                input: bindings(values, input, frames)?,
                input_schema: None,
                output_schema: output_schema.clone(),
                output_repair_attempts: None,
                role: Some(role.clone()),
                prompt: Some(session_prompt(values, prompt, frames)?),
                requires: requires.clone(),
                tier: tier.clone(),
                timeout_minutes: None,
                parent_session_ids: Vec::new(),
                adopt_session_id: None,
                // The run's agent, for a node that names no tier: a tier is
                // the node's own placement answer, and the admission refuses
                // a request naming both.
                agent: if tier.is_some() {
                    None
                } else {
                    self.record.agent.clone()
                },
            }),
            WorkflowNode::Script {
                asset,
                description,
                input,
                output_schema,
                ..
            } => {
                let reference = self
                    .definition
                    .assets
                    .iter()
                    .find(|candidate| &candidate.path == asset)
                    .ok_or_else(|| {
                        BindError::Failed(ContractError::new(
                            ContractErrorCode::AssetUnavailable,
                            format!("script asset '{asset}' is not listed in the definition"),
                        ))
                    })?;
                let content = self.assets.get(asset).ok_or_else(|| {
                    BindError::Failed(ContractError::new(
                        ContractErrorCode::AssetUnavailable,
                        format!("script asset '{asset}' is not in the run's pinned bundle"),
                    ))
                })?;
                let interpreter = reference
                    .interpreter
                    .as_deref()
                    .and_then(|name| {
                        ScriptInterpreter::ALL.into_iter().find(|i| i.as_str() == name)
                    })
                    .or_else(|| ScriptInterpreter::infer(asset))
                    .ok_or_else(|| {
                        BindError::Failed(ContractError::new(
                            ContractErrorCode::AssetUnavailable,
                            format!("script asset '{asset}' names no runnable interpreter"),
                        ))
                    })?;
                let mut requires = Vec::with_capacity(reference.required_capabilities.len());
                for capability in &reference.required_capabilities {
                    let feature: RequiredFeature =
                        serde_json::from_value(json!({"feature": capability})).map_err(|err| {
                            BindError::Failed(ContractError::new(
                                ContractErrorCode::AssetUnavailable,
                                format!(
                                    "script asset '{asset}' requires '{capability}', which is not \
                                     a feature name: {err}"
                                ),
                            ))
                        })?;
                    requires.push(feature);
                }
                CreateOperationRequest::Script(ScriptOperationRequest {
                    contract_version,
                    key,
                    scope,
                    asset: ScriptAsset {
                        path: asset.clone(),
                        digest: reference.digest.clone(),
                        interpreter,
                        content: content.clone(),
                    },
                    description: description.clone(),
                    input: bindings(values, input, frames)?,
                    input_schema: None,
                    output_schema: output_schema.clone(),
                    requires,
                    timeout_seconds: None,
                    idempotent: false,
                    parent_session_ids: Vec::new(),
                })
            }
            WorkflowNode::Workflow {
                workflow,
                input,
                output_schema,
                ..
            } => CreateOperationRequest::Workflow(WorkflowOperationRequest {
                contract_version,
                key,
                scope,
                command: workflow.name.clone(),
                args: Vec::new(),
                input: bindings(values, input, frames)?,
                input_schema: None,
                output_schema: output_schema.clone(),
                requires: Vec::new(),
                timeout_seconds: None,
                parent_session_ids: Vec::new(),
            }),
            WorkflowNode::Action {
                action,
                input,
                output_schema,
                ..
            } => CreateOperationRequest::Integration(IntegrationOperationRequest {
                contract_version,
                key,
                scope,
                action: action.clone(),
                input: bindings(values, input, frames)?,
                input_schema: None,
                output_schema: output_schema.clone(),
            }),
            WorkflowNode::Wait {
                until,
                timeout_seconds,
                ..
            } => {
                let until = match until {
                    WaitCondition::Deadline { at } => match values.eval(at, frames) {
                        Eval::Known(Value::String(at)) => {
                            chrono::DateTime::parse_from_rfc3339(&at).map_err(|err| {
                                BindError::Failed(ContractError::new(
                                    ContractErrorCode::InvalidOperation,
                                    format!("the wait's deadline '{at}' is not RFC 3339: {err}"),
                                ))
                            })?;
                            WaitUntil::Deadline { at }
                        }
                        Eval::Known(other) => {
                            return Err(BindError::Failed(ContractError::new(
                                ContractErrorCode::InvalidOperation,
                                format!("the wait's deadline evaluated to {other}, not a string"),
                            )));
                        }
                        Eval::Unknown(why) => {
                            return Err(BindError::Blocked(ContractError::new(
                                ContractErrorCode::ConditionUnknown,
                                format!("the wait's deadline is unknown ({why})"),
                            )));
                        }
                    },
                    WaitCondition::Event { event, correlation } => {
                        let correlation = match correlation {
                            None => None,
                            Some(expression) => match values.eval(expression, frames) {
                                Eval::Known(value) => {
                                    let Some(text) = key_text(&value).filter(|t| is_identifier(t))
                                    else {
                                        return Err(BindError::Failed(ContractError::new(
                                            ContractErrorCode::InvalidOperation,
                                            format!(
                                                "the wait's correlation evaluated to {value}, \
                                                 which is not a correlation key"
                                            ),
                                        )));
                                    };
                                    Some(text)
                                }
                                Eval::Unknown(why) => {
                                    return Err(BindError::Blocked(ContractError::new(
                                        ContractErrorCode::ConditionUnknown,
                                        format!("the wait's correlation is unknown ({why})"),
                                    )));
                                }
                            },
                        };
                        WaitUntil::Event {
                            event: event.clone(),
                            correlation,
                        }
                    }
                    WaitCondition::Operation { node: target } => {
                        // A wait on another node is a wait on that node's
                        // operation, which must exist first.
                        let Some(target_id) = values.resolve_instance(target, frames) else {
                            return Ok(None);
                        };
                        let Some(operation) =
                            values.state(&target_id).and_then(|target| target.operation_id.clone())
                        else {
                            return Ok(None);
                        };
                        if !self.env.operations.contains_key(&operation) {
                            return Ok(None);
                        }
                        WaitUntil::Operation {
                            operation_id: operation,
                        }
                    }
                    WaitCondition::HumanResponse { question } => WaitUntil::HumanResponse {
                        question: question.clone(),
                        options: Vec::new(),
                    },
                };
                CreateOperationRequest::Wait(WaitOperationRequest {
                    contract_version,
                    key,
                    scope,
                    until,
                    timeout_seconds: *timeout_seconds,
                    output_schema: None,
                })
            }
            WorkflowNode::Observe { .. } | WorkflowNode::Extension { .. } => {
                return Err(BindError::Failed(ContractError::new(
                    ContractErrorCode::UnsupportedOperationKind,
                    format!("node '{}' cannot be executed by this server", node.id()),
                )));
            }
            _ => {
                return Err(BindError::Failed(ContractError::new(
                    ContractErrorCode::ExecutionFailed,
                    format!("node '{}' is not an operation node", node.id()),
                )));
            }
        }))
    }
}

/// An operation node's evaluated input bindings.
fn bindings(
    values: &Values<'_>,
    bindings: &BTreeMap<String, Expression>,
    frames: &[InstanceFrame],
) -> Result<Option<Value>, BindError> {
    if bindings.is_empty() {
        return Ok(None);
    }
    let mut input = Map::new();
    for (name, expression) in bindings {
        match values.eval(expression, frames) {
            Eval::Known(value) => {
                input.insert(name.clone(), value);
            }
            Eval::Unknown(why) => {
                return Err(BindError::Blocked(ContractError::new(
                    ContractErrorCode::ConditionUnknown,
                    format!("input '{name}' is unknown ({why}); the node waits for it"),
                )));
            }
        }
    }
    Ok(Some(Value::Object(input)))
}

/// The prompt a session node launches with: its fixed text, or its computed
/// prompt evaluated now ([`SessionPrompt`]).
///
/// Held to what a bound input is: an unknown prompt BLOCKS the node until it
/// is known — a session is never launched on a guessed prompt — and a value
/// that is not a non-empty string can never become one, so the node fails.
fn session_prompt(
    values: &Values<'_>,
    prompt: &SessionPrompt,
    frames: &[InstanceFrame],
) -> Result<String, BindError> {
    let expression = match prompt {
        SessionPrompt::Text(text) => return Ok(text.clone()),
        SessionPrompt::Expression(expression) => expression,
    };
    match values.eval(expression, frames) {
        Eval::Known(Value::String(text)) if !text.trim().is_empty() => Ok(text),
        Eval::Known(other) => Err(BindError::Failed(
            ContractError::new(
                ContractErrorCode::InvalidOperation,
                format!(
                    "the session's prompt evaluated to {}, not a non-empty string",
                    match other {
                        Value::String(_) => "a blank string",
                        Value::Null => "null",
                        Value::Bool(_) => "a boolean",
                        Value::Number(_) => "a number",
                        Value::Array(_) => "an array",
                        Value::Object(_) => "an object",
                    }
                ),
            )
            .with_field("prompt"),
        )),
        Eval::Unknown(why) => Err(BindError::Blocked(
            ContractError::new(
                ContractErrorCode::ConditionUnknown,
                format!("the session's prompt is unknown ({why}); the node waits for it"),
            )
            .with_field("prompt"),
        )),
    }
}

// ---------------------------------------------------------------------------
// The step
// ---------------------------------------------------------------------------

/// Where a lowered subgraph starts: the nodes its entry depends on, and the
/// guard its entry carries (a condition's branch).
#[derive(Debug, Clone, Default)]
struct Entry {
    deps: Vec<String>,
    guard: Option<Guard>,
}

/// One step over a run.
struct Step<'d, 'e> {
    definition: &'d WorkflowDefinition,
    assets: &'d BTreeMap<String, String>,
    nodes: HashMap<&'d str, NodeInfo<'d>>,
    record: &'d mut WorkflowRunRecord,
    control: &'d mut RunControl,
    doc: GraphDocument,
    metas: BTreeMap<String, InstanceMeta>,
    controls: BTreeMap<String, InstanceControl>,
    env: &'e StepEnv<'e>,
    now: String,
    cost_admitted: f64,
}

/// Run one step: lower what the run has reached into the scheduler's
/// document, let the scheduler fold what the run's operations got to and
/// admit, resolve and cancel, materialize the rounds its decisions reach, and
/// settle the run when it can. Mutates `run` and `instances` in place; the
/// handler commits the changed ones and performs `effects` after the commit
/// lands.
pub fn step(
    run: &mut StoredRun,
    instances: &mut BTreeMap<String, StoredInstance>,
    env: &StepEnv<'_>,
) -> StepOutcome {
    if run.record.status.is_terminal() {
        return StepOutcome::default();
    }
    let record_before = run.record.clone();
    let control_before = run.control.clone();
    let before = instances.clone();
    let StoredRun {
        definition,
        assets,
        record,
        control,
        ..
    } = run;

    let mut ordered: Vec<&StoredInstance> = instances.values().collect();
    ordered.sort_by_key(|instance| instance.meta.seq);
    let mut doc = GraphDocument::extended(definition.policies.resources.max_concurrency);
    let mut metas = BTreeMap::new();
    let mut controls = BTreeMap::new();
    for instance in ordered {
        doc.push(instance.node.clone(), instance.state.clone());
        metas.insert(instance.node.id.clone(), instance.meta.clone());
        controls.insert(instance.node.id.clone(), instance.control.clone());
    }
    let mut step = Step {
        definition,
        assets,
        nodes: index(definition),
        record,
        control,
        doc,
        metas,
        controls,
        env,
        now: env.now.to_rfc3339(),
        cost_admitted: 0.0,
    };
    let effects = step.run(&before);
    let Step {
        doc,
        mut metas,
        mut controls,
        now,
        ..
    } = step;

    // Write the document back into the instances; an instance that changed
    // gets a new revision.
    let specs: HashMap<String, GraphNode> =
        doc.graph.nodes.into_iter().map(|node| (node.id.clone(), node)).collect();
    let mut next = BTreeMap::new();
    let mut changed = false;
    for state in doc.nodes {
        let id = state.id.clone();
        let (Some(node), Some(mut meta)) = (specs.get(&id).cloned(), metas.remove(&id)) else {
            continue;
        };
        let control = controls.remove(&id).unwrap_or_default();
        let previous = before.get(&id);
        let stored_revision = previous.and_then(|previous| previous.stored_revision);
        let same = previous.is_some_and(|previous| {
            previous.node == node
                && previous.state == state
                && previous.meta == meta
                && previous.control == control
        });
        if !same {
            changed = true;
            if let Some(previous) = previous {
                meta.revision = previous.meta.revision + 1;
                meta.updated_at = now.clone();
            }
            if wire_status(&state).is_terminal() && meta.settled_at.is_none() {
                meta.settled_at = Some(now.clone());
            }
        }
        next.insert(
            id,
            StoredInstance {
                node,
                state,
                meta,
                control,
                stored_revision,
            },
        );
    }
    *instances = next;
    changed |= run.record != record_before || run.control != control_before;
    StepOutcome { changed, effects }
}

impl Step<'_, '_> {
    fn run(&mut self, before: &BTreeMap<String, StoredInstance>) -> StepEffects {
        if self.record.rounds.is_empty() {
            self.record.rounds.push(RoundRecord {
                round: 0,
                repeat_node: None,
                repeat_instance: None,
                iteration: None,
                started_at: self.now.clone(),
                settled_at: None,
                status: None,
            });
            self.control.next_round = 1;
            self.event(RunEventKind::RunStarted, None, None, None);
            self.event(
                RunEventKind::RoundStarted,
                None,
                None,
                Some("round 0".into()),
            );
        }
        let root = self.root_id();
        if !self.doc.nodes.iter().any(|node| node.id == root) {
            let body = &self.definition.body;
            if let Err(error) = self.lower(body, &[], &Entry::default(), None, 0) {
                self.decide(PendingOutcome::Failed { error });
            }
        }

        self.check_duration();
        self.check_cost();
        if let Some(role) = self.control.cancel_requested_by.clone() {
            if self.control.outcome.is_none() {
                let error = ContractError::new(
                    ContractErrorCode::Cancelled,
                    format!("cancelled through the run lifecycle by role '{role}'"),
                );
                self.decide(PendingOutcome::Cancelled { error });
            }
        }
        self.doc.halted = self.halt_reason();

        let empty_sessions = HashMap::new();
        let mut effects = StepEffects::default();
        for _ in 0..MAX_STEP_PASSES {
            let observations = Observations {
                sessions: &empty_sessions,
                operations: self.env.operations,
                refusals: self.env.refusals,
            };
            let mut binder = Binder {
                definition: self.definition,
                assets: self.assets,
                nodes: &self.nodes,
                metas: &self.metas,
                record: &*self.record,
                env: self.env,
                cost_admitted: self.cost_admitted,
                requests: Vec::new(),
                refused: None,
            };
            let reconciled = task_graph::reconcile_with(&mut self.doc, &observations, &mut binder);
            let Binder {
                requests,
                refused,
                cost_admitted,
                ..
            } = binder;
            self.cost_admitted = cost_admitted;
            for (id, request) in requests {
                if let Some(meta) = self.metas.get_mut(&id) {
                    meta.input = request.input().cloned();
                }
                self.controls.entry(id).or_default().request = Some(request);
            }
            if let Some(blocker) = refused {
                self.freeze(blocker);
            }
            effects = reconciled.effects;
            let mut moved = self.expand();
            moved |= self.completion();
            if !moved {
                break;
            }
            self.doc.halted = self.halt_reason();
        }
        self.record_instance_events(before);
        self.settle();
        effects
    }

    fn root_id(&self) -> String {
        node_instance_id(&self.record.id, self.definition.body.id(), &[])
    }

    fn halt_reason(&self) -> Option<String> {
        if let Some(frozen) = &self.control.frozen {
            return Some(frozen.detail.clone());
        }
        self.control.outcome.as_ref().map(|outcome| match outcome {
            PendingOutcome::Succeeded { .. } => "the run succeeded".to_string(),
            PendingOutcome::Failed { error } => format!("the run failed: {}", error.detail),
            PendingOutcome::Cancelled { error } => {
                format!("the run was cancelled: {}", error.detail)
            }
        })
    }

    /// The run cannot take decisions: it decided its outcome, or a run-wide
    /// budget ran out.
    fn stopping(&self) -> bool {
        self.control.outcome.is_some() || self.control.frozen.is_some()
    }

    // -- bookkeeping ------------------------------------------------------------

    fn event(
        &mut self,
        kind: RunEventKind,
        instance_id: Option<&str>,
        node_id: Option<&str>,
        detail: Option<String>,
    ) {
        let seq = self.control.next_event_seq;
        self.control.next_event_seq += 1;
        self.record.events.push(RunEvent {
            seq,
            at: self.now.clone(),
            kind,
            instance_id: instance_id.map(str::to_string),
            node_id: node_id.map(str::to_string),
            detail,
        });
        if self.record.events.len() > MAX_RUN_EVENTS {
            let excess = self.record.events.len() - MAX_RUN_EVENTS;
            self.record.events.drain(..excess);
        }
    }

    /// Record what happened to every instance this step, as the difference
    /// between the instances read and the document now: materialized,
    /// admitted, decided, blocked, unblocked, settled.
    fn record_instance_events(&mut self, before: &BTreeMap<String, StoredInstance>) {
        let mut entries: Vec<(u64, String)> =
            self.metas.iter().map(|(id, meta)| (meta.seq, id.clone())).collect();
        entries.sort();
        for (_, id) in entries {
            let Some(state) = self.doc.node(&id).cloned() else {
                continue;
            };
            let Some(meta) = self.metas.get(&id).cloned() else {
                continue;
            };
            let node_id = meta.node_id.as_str();
            let previous = before.get(&id);
            if previous.is_none() {
                self.event(
                    RunEventKind::InstanceMaterialized,
                    Some(&id),
                    Some(node_id),
                    Some(format!("round {}: {}", meta.round, meta.path)),
                );
            }
            let was = previous.map(|previous| &previous.state);
            if state.operation_id.is_some() && was.is_none_or(|was| was.operation_id.is_none()) {
                self.event(
                    RunEventKind::InstanceAdmitted,
                    Some(&id),
                    Some(node_id),
                    state.operation_id.as_ref().map(|operation| format!("operation {operation}")),
                );
            }
            let decision = match &meta.repeat {
                Some(repeat) => serde_json::to_value(repeat).ok(),
                None => state.decision.clone(),
            };
            let decided_before = previous.and_then(|previous| match &previous.meta.repeat {
                Some(repeat) => serde_json::to_value(repeat).ok(),
                None => previous.state.decision.clone(),
            });
            if decision.is_some() && decision != decided_before {
                self.event(
                    RunEventKind::DecisionRecorded,
                    Some(&id),
                    Some(node_id),
                    decision.as_ref().map(truncate_json),
                );
            }
            let status = wire_status(&state);
            let was_status = was.map(wire_status);
            if was_status == Some(status) && was.is_some_and(|was| was.error == state.error) {
                continue;
            }
            if status.is_terminal() {
                self.event(
                    RunEventKind::InstanceSettled,
                    Some(&id),
                    Some(node_id),
                    Some(match &state.error {
                        Some(error) => format!("{status}: {error}"),
                        None => status.to_string(),
                    }),
                );
            } else if matches!(
                status,
                NodeInstanceStatus::Blocked | NodeInstanceStatus::Deferred
            ) {
                self.event(
                    RunEventKind::Blocked,
                    Some(&id),
                    Some(node_id),
                    state.error.as_ref().map(ToString::to_string),
                );
            } else if matches!(
                was_status,
                Some(NodeInstanceStatus::Blocked | NodeInstanceStatus::Deferred)
            ) {
                self.event(RunEventKind::Unblocked, Some(&id), Some(node_id), None);
            }
        }
    }

    // -- lowering -----------------------------------------------------------------

    fn id(&self, node_id: &str, router: Option<RouterPart>, frames: &[InstanceFrame]) -> String {
        node_instance_id(&self.record.id, &instance_key(node_id, router), frames)
    }

    /// Materialize one scheduler node (once: an instance that exists is
    /// returned as it is).
    #[allow(clippy::too_many_arguments)]
    fn materialize(
        &mut self,
        node_id: &str,
        router: Option<RouterPart>,
        wire_kind: &str,
        kind: ExtendedKind,
        role: &str,
        frames: &[InstanceFrame],
        entry: &Entry,
        parent: Option<&str>,
        round: u32,
    ) -> Result<String, ContractError> {
        let key = instance_key(node_id, router);
        let id = node_instance_id(&self.record.id, &key, frames);
        if self.metas.contains_key(&id) {
            return Ok(id);
        }
        if self.metas.len() >= MAX_INSTANCES_PER_RUN {
            return Err(ContractError::new(
                ContractErrorCode::PolicyViolation,
                format!(
                    "the run already materialized {MAX_INSTANCES_PER_RUN} node instances, the most \
                     one run may hold"
                ),
            )
            .with_node(node_id));
        }
        let (iteration, item_key) = match frames.last() {
            Some(InstanceFrame::Iteration { iteration, .. }) => (Some(*iteration), None),
            Some(InstanceFrame::Item { key, .. }) => (None, Some(key.clone())),
            None => (None, None),
        };
        let spec = GraphNode::extended(
            id.clone(),
            node_id.to_string(),
            role.to_string(),
            kind,
            entry.deps.clone(),
            entry.guard.clone(),
        );
        let state = NodeState::initial(&spec);
        let seq = self.control.next_seq;
        self.control.next_seq += 1;
        self.metas.insert(
            id.clone(),
            InstanceMeta {
                run_id: self.record.id.clone(),
                node_id: node_id.to_string(),
                kind: wire_kind.to_string(),
                router,
                path: instance_path(&key, frames),
                frames: frames.to_vec(),
                parent_id: parent.map(str::to_string),
                round,
                iteration,
                item_key,
                seq,
                input: None,
                repeat: None,
                revision: 1,
                created_at: self.now.clone(),
                updated_at: self.now.clone(),
                settled_at: None,
            },
        );
        self.doc.push(spec, state);
        Ok(id)
    }

    /// The join a control node's instance is: `all` failing on a failed
    /// dependency, unless the node says otherwise.
    fn all() -> JoinPolicy {
        JoinPolicy::All {
            on_failed: ah_rest_api_contract::workflow::FailedBranchPolicy::Fail,
        }
    }

    /// Lower `node` in `frames` into the document, its entry depending on
    /// `entry`; returns the id of its EXIT — the node whose status is the
    /// node's outcome (an operation itself, a control node's join).
    fn lower(
        &mut self,
        node: &WorkflowNode,
        frames: &[InstanceFrame],
        entry: &Entry,
        parent: Option<&str>,
        round: u32,
    ) -> Result<String, ContractError> {
        let id = node.id();
        let exit_id = self.id(id, None, frames);
        if self.metas.contains_key(&exit_id) {
            return Ok(exit_id);
        }
        match node {
            WorkflowNode::Sequence { steps, .. } => {
                let join = Entry::default();
                let exit = self.materialize(
                    id,
                    None,
                    node.kind(),
                    ExtendedKind::Join {
                        join: Self::all(),
                        expanding: false,
                    },
                    node.kind(),
                    frames,
                    &join,
                    parent,
                    round,
                )?;
                let mut previous = entry.clone();
                let mut exits = Vec::with_capacity(steps.len());
                for step in steps {
                    let step_exit = self.lower(step, frames, &previous, Some(&exit), round)?;
                    exits.push(step_exit.clone());
                    previous = Entry {
                        deps: vec![step_exit],
                        guard: None,
                    };
                }
                if exits.is_empty() {
                    exits = entry.deps.clone();
                }
                self.set_deps(&exit, exits);
                Ok(exit)
            }
            WorkflowNode::Condition {
                when_true,
                when_false,
                ..
            } => {
                let exit = self.materialize(
                    id,
                    None,
                    node.kind(),
                    ExtendedKind::Join {
                        join: Self::all(),
                        expanding: false,
                    },
                    node.kind(),
                    frames,
                    &Entry::default(),
                    parent,
                    round,
                )?;
                let router = self.materialize(
                    id,
                    Some(RouterPart::Test),
                    ROUTER_KIND,
                    ExtendedKind::Router,
                    ROUTER_KIND,
                    frames,
                    entry,
                    Some(&exit),
                    round,
                )?;
                let mut deps = vec![router.clone()];
                for (branch, taken) in [(when_true, true), (when_false, false)] {
                    if let Some(branch) = branch {
                        let guarded = Entry {
                            deps: vec![router.clone()],
                            guard: Some(Guard {
                                router: router.clone(),
                                branch: taken,
                            }),
                        };
                        deps.push(self.lower(branch, frames, &guarded, Some(&exit), round)?);
                    }
                }
                self.set_deps(&exit, deps);
                Ok(exit)
            }
            WorkflowNode::Parallel { branches, join, .. } => {
                let exit = self.materialize(
                    id,
                    None,
                    node.kind(),
                    ExtendedKind::Join {
                        join: join.clone(),
                        expanding: false,
                    },
                    node.kind(),
                    frames,
                    &Entry::default(),
                    parent,
                    round,
                )?;
                let mut deps = Vec::with_capacity(branches.len());
                for branch in branches {
                    deps.push(self.lower(branch, frames, entry, Some(&exit), round)?);
                }
                self.set_deps(&exit, deps);
                Ok(exit)
            }
            WorkflowNode::ForEach { .. } => {
                let exit = self.materialize(
                    id,
                    None,
                    node.kind(),
                    ExtendedKind::Join {
                        join: Self::all(),
                        expanding: true,
                    },
                    node.kind(),
                    frames,
                    &Entry::default(),
                    parent,
                    round,
                )?;
                let items = self.materialize(
                    id,
                    Some(RouterPart::Items),
                    ROUTER_KIND,
                    ExtendedKind::Router,
                    ROUTER_KIND,
                    frames,
                    entry,
                    Some(&exit),
                    round,
                )?;
                self.set_deps(&exit, vec![items]);
                Ok(exit)
            }
            WorkflowNode::RepeatUntil { .. } => {
                let exit = self.materialize(
                    id,
                    None,
                    node.kind(),
                    ExtendedKind::Join {
                        join: Self::all(),
                        expanding: true,
                    },
                    node.kind(),
                    frames,
                    &Entry::default(),
                    parent,
                    round,
                )?;
                let init = self.materialize(
                    id,
                    Some(RouterPart::Init),
                    ROUTER_KIND,
                    ExtendedKind::Router,
                    ROUTER_KIND,
                    frames,
                    entry,
                    Some(&exit),
                    round,
                )?;
                self.set_deps(&exit, vec![init]);
                if let Some(meta) = self.metas.get_mut(&exit) {
                    meta.repeat = Some(RepeatDecision::default());
                }
                Ok(exit)
            }
            _ => {
                let operation = match node_operation_kind(node) {
                    Some(Some(kind)) => kind,
                    _ => {
                        return Err(ContractError::new(
                            ContractErrorCode::UnsupportedOperationKind,
                            format!("node '{id}' cannot be executed by this server"),
                        )
                        .with_node(id));
                    }
                };
                let role = match node {
                    WorkflowNode::Session { role, .. } => role.as_str(),
                    _ => node.kind(),
                };
                self.materialize(
                    id,
                    None,
                    node.kind(),
                    ExtendedKind::Operation { operation },
                    role,
                    frames,
                    entry,
                    parent,
                    round,
                )
            }
        }
    }

    /// Set a join's dependencies (the scheduler state mirrors them).
    fn set_deps(&mut self, id: &str, deps: Vec<String>) {
        if let Some(spec) = self.doc.spec_mut(id) {
            spec.depends_on = deps.clone();
        }
        if let Some(state) = self.doc.node_state_mut(id) {
            state.depends_on = deps;
        }
    }

    fn set_expanding(&mut self, id: &str, value: bool) {
        if let Some(spec) = self.doc.spec_mut(id) {
            if let Some(task_graph::ExtendedNode {
                kind: ExtendedKind::Join { expanding, .. },
                ..
            }) = spec.extended.as_mut()
            {
                *expanding = value;
            }
        }
    }

    fn expanding(&self, id: &str) -> bool {
        matches!(
            self.doc
                .spec_of(id)
                .and_then(|spec| spec.extended.as_ref())
                .map(|ext| &ext.kind),
            Some(ExtendedKind::Join {
                expanding: true,
                ..
            })
        )
    }

    fn status_of(&self, id: &str) -> Option<NodeStatus> {
        self.doc.node(id).map(|state| state.status)
    }

    // -- rounds -------------------------------------------------------------------

    /// Materialize the rounds the scheduler's decisions now reach: one body
    /// per item of a for-each whose items are decided, and the next
    /// iteration of a repeat whose `until` was false. Returns whether
    /// anything was materialized or released. A stopping run materializes
    /// nothing: control reaching a node is a decision.
    fn expand(&mut self) -> bool {
        if self.stopping() {
            return false;
        }
        let mut moved = false;
        let open: Vec<(u64, String)> = self
            .metas
            .iter()
            .filter(|(id, meta)| meta.router.is_none() && self.expanding(id))
            .map(|(id, meta)| (meta.seq, id.clone()))
            .collect();
        let mut open = open;
        open.sort();
        for (_, id) in open {
            let Some(meta) = self.metas.get(&id).cloned() else {
                continue;
            };
            let Some(node) = self.nodes.get(meta.node_id.as_str()).map(|info| info.node) else {
                continue;
            };
            let result = match node {
                WorkflowNode::ForEach {
                    body,
                    max_concurrency,
                    ..
                } => self.expand_for_each(&id, &meta, body, *max_concurrency),
                WorkflowNode::RepeatUntil {
                    body,
                    max_iterations,
                    ..
                } => self.expand_repeat(&id, &meta, body, *max_iterations),
                _ => Ok(false),
            };
            match result {
                Ok(step) => moved |= step,
                Err(error) => {
                    // The round could not be materialized (the run's
                    // instance ceiling): the loop fails.
                    if let Some(state) = self.doc.node_state_mut(&id) {
                        state.status = NodeStatus::Failed;
                        state.error = Some(error);
                    }
                    self.set_expanding(&id, false);
                    moved = true;
                }
            }
        }
        moved
    }

    fn expand_for_each(
        &mut self,
        exit: &str,
        meta: &InstanceMeta,
        body: &WorkflowNode,
        max_concurrency: Option<u32>,
    ) -> Result<bool, ContractError> {
        let items_id = self.id(&meta.node_id, Some(RouterPart::Items), &meta.frames);
        match self.status_of(&items_id) {
            Some(NodeStatus::Succeeded) => {}
            Some(status) if status.is_terminal() => {
                // No items were decided: the join reads the router's outcome.
                self.set_expanding(exit, false);
                return Ok(true);
            }
            _ => return Ok(false),
        }
        let items: Vec<ForEachItem> = self
            .doc
            .node(&items_id)
            .and_then(|state| state.decision.as_ref())
            .and_then(|decision| decision.get("items"))
            .cloned()
            .and_then(|items| serde_json::from_value(items).ok())
            .unwrap_or_default();
        let window = max_concurrency.map(|max| max.max(1) as usize);
        let mut deps = vec![items_id.clone()];
        let mut item_exits: Vec<String> = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let mut frames = meta.frames.clone();
            frames.push(InstanceFrame::Item {
                node: meta.node_id.clone(),
                key: item.key.clone(),
            });
            // At most `maxConcurrency` items in flight: an item's body
            // starts after the body `maxConcurrency` places before it ended
            // — a declared serial constraint, expressed as the scheduler's
            // own ordering edge.
            let mut entry = Entry {
                deps: vec![items_id.clone()],
                guard: None,
            };
            if let Some(window) = window {
                if i >= window {
                    entry.deps.push(item_exits[i - window].clone());
                }
            }
            let item_exit = self.lower(body, &frames, &entry, Some(exit), meta.round)?;
            item_exits.push(item_exit);
        }
        deps.extend(item_exits);
        self.set_deps(exit, deps);
        self.set_expanding(exit, false);
        Ok(true)
    }

    fn expand_repeat(
        &mut self,
        exit: &str,
        meta: &InstanceMeta,
        body: &WorkflowNode,
        max_iterations: u32,
    ) -> Result<bool, ContractError> {
        if self.status_of(exit) == Some(NodeStatus::Blocked) {
            // Out of iterations: blocked for good, never converged.
            return Ok(false);
        }
        let init_id = self.id(&meta.node_id, Some(RouterPart::Init), &meta.frames);
        match self.status_of(&init_id) {
            Some(NodeStatus::Succeeded) => {}
            Some(status) if status.is_terminal() => {
                self.set_expanding(exit, false);
                return Ok(true);
            }
            _ => return Ok(false),
        }
        let mut decision = meta.repeat.clone().unwrap_or_default();
        if decision.iterations == 0 {
            let state = self
                .doc
                .node(&init_id)
                .and_then(|state| state.decision.as_ref())
                .and_then(|decision| decision.get("state"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            return self.start_iteration(exit, meta, body, &mut decision, state, init_id);
        }
        let iteration = decision.iterations;
        let mut frames = meta.frames.clone();
        frames.push(InstanceFrame::Iteration {
            node: meta.node_id.clone(),
            iteration,
        });
        let body_exit = self.id(body.id(), None, &frames);
        let until_id = self.id(&meta.node_id, Some(RouterPart::Until), &frames);
        let round = decision.history.last().map(|entry| entry.round).unwrap_or_default();
        let mut moved = false;
        match self.status_of(&body_exit) {
            Some(NodeStatus::Succeeded) => {
                moved |= self.settle_round(round, NodeInstanceStatus::Succeeded);
            }
            Some(status) if status.is_terminal() => {
                let status = if status == NodeStatus::Cancelled {
                    NodeInstanceStatus::Cancelled
                } else {
                    NodeInstanceStatus::Failed
                };
                self.settle_round(round, status);
                self.set_expanding(exit, false);
                return Ok(true);
            }
            _ => return Ok(moved),
        }
        match self.status_of(&until_id) {
            Some(NodeStatus::Succeeded) => {}
            Some(status) if status.is_terminal() => {
                self.set_expanding(exit, false);
                return Ok(true);
            }
            _ => return Ok(moved),
        }
        let until = self
            .doc
            .node(&until_id)
            .and_then(|state| state.decision.clone())
            .unwrap_or(Value::Null);
        let converged = until.get("until").and_then(Value::as_bool) == Some(true);
        if let Some(last) = decision.history.last_mut() {
            last.until = Some(converged);
        }
        if converged {
            decision.converged = Some(true);
            self.set_repeat(exit, decision);
            self.set_expanding(exit, false);
            return Ok(true);
        }
        if iteration >= max_iterations {
            decision.converged = Some(false);
            self.set_repeat(exit, decision);
            task_graph::block_node(
                &mut self.doc,
                exit,
                ContractError::new(
                    ContractErrorCode::BudgetExhausted,
                    format!(
                        "the repeat did not converge in its maxIterations ({max_iterations}); an \
                         exhausted iteration budget is never convergence"
                    ),
                )
                .with_node(meta.node_id.clone())
                .with_budget(BudgetShortfall {
                    unit: "iterations".to_string(),
                    remaining: Some(0.0),
                    reserved: 0.0,
                    available: Some(0.0),
                    required: f64::from(max_iterations) + 1.0,
                }),
            );
            return Ok(true);
        }
        let next = until.get("next").cloned().unwrap_or_else(|| json!({}));
        self.start_iteration(exit, meta, body, &mut decision, next, until_id)
    }

    fn set_repeat(&mut self, exit: &str, decision: RepeatDecision) {
        if let Some(meta) = self.metas.get_mut(exit) {
            meta.repeat = Some(decision);
        }
    }

    /// Open the next iteration of a repeat as a new round, after `after`, if
    /// the run's iteration budget allows; otherwise block the repeat.
    fn start_iteration(
        &mut self,
        exit: &str,
        meta: &InstanceMeta,
        body: &WorkflowNode,
        decision: &mut RepeatDecision,
        state: Value,
        after: String,
    ) -> Result<bool, ContractError> {
        if let Some(max) = self.definition.policies.resources.max_iterations {
            if self.record.budgets.iterations_used >= max {
                decision.converged = Some(false);
                self.set_repeat(exit, decision.clone());
                task_graph::block_node(
                    &mut self.doc,
                    exit,
                    ContractError::new(
                        ContractErrorCode::BudgetExhausted,
                        format!(
                            "the run's iteration budget (policies.resources.maxIterations {max}) \
                             is spent across its repeats; the repeat is blocked and claims no \
                             convergence"
                        ),
                    )
                    .with_node(meta.node_id.clone())
                    .with_budget(BudgetShortfall {
                        unit: "iterations".to_string(),
                        remaining: Some(0.0),
                        reserved: 0.0,
                        available: Some(0.0),
                        required: 1.0,
                    }),
                );
                return Ok(true);
            }
        }
        let iteration = decision.iterations + 1;
        let round = self.control.next_round;
        self.control.next_round += 1;
        self.record.budgets.iterations_used += 1;
        decision.iterations = iteration;
        decision.history.push(IterationRecord {
            iteration,
            round,
            state,
            until: None,
        });
        self.record.rounds.push(RoundRecord {
            round,
            repeat_node: Some(meta.node_id.clone()),
            repeat_instance: Some(exit.to_string()),
            iteration: Some(iteration),
            started_at: self.now.clone(),
            settled_at: None,
            status: None,
        });
        self.set_repeat(exit, decision.clone());
        self.event(
            RunEventKind::RoundStarted,
            Some(exit),
            Some(&meta.node_id),
            Some(format!("round {round}: iteration {iteration}")),
        );
        let mut frames = meta.frames.clone();
        frames.push(InstanceFrame::Iteration {
            node: meta.node_id.clone(),
            iteration,
        });
        let entry = Entry {
            deps: vec![after],
            guard: None,
        };
        let body_exit = self.lower(body, &frames, &entry, Some(exit), round)?;
        let until = self.materialize(
            &meta.node_id,
            Some(RouterPart::Until),
            ROUTER_KIND,
            ExtendedKind::Router,
            ROUTER_KIND,
            &frames,
            &Entry {
                deps: vec![body_exit.clone()],
                guard: None,
            },
            Some(exit),
            round,
        )?;
        let mut deps =
            self.doc.spec_of(exit).map(|spec| spec.depends_on.clone()).unwrap_or_default();
        deps.push(body_exit);
        deps.push(until);
        self.set_deps(exit, deps);
        Ok(true)
    }

    fn settle_round(&mut self, round: u32, status: NodeInstanceStatus) -> bool {
        let now = self.now.clone();
        let Some(record) = self.record.rounds.iter_mut().find(|entry| entry.round == round) else {
            return false;
        };
        if record.settled_at.is_some() {
            return false;
        }
        record.settled_at = Some(now);
        record.status = Some(status);
        let (repeat_instance, repeat_node) =
            (record.repeat_instance.clone(), record.repeat_node.clone());
        self.event(
            RunEventKind::RoundSettled,
            repeat_instance.as_deref(),
            repeat_node.as_deref(),
            Some(format!("round {round}: {status}")),
        );
        true
    }

    // -- budgets ------------------------------------------------------------------

    fn check_duration(&mut self) {
        let limits = &self.definition.policies.resources;
        let created = crate::task_operations::parse_instant(&self.record.created_at).ok();
        let deadline = match (limits.max_duration_seconds, created) {
            (Some(seconds), Some(created)) => i64::try_from(seconds)
                .ok()
                .and_then(chrono::Duration::try_seconds)
                .and_then(|duration| created.checked_add_signed(duration)),
            _ => None,
        };
        let Some(deadline) = deadline else {
            return;
        };
        let text = deadline.to_rfc3339();
        if self.record.budgets.deadline.as_deref() != Some(text.as_str()) {
            self.record.budgets.deadline = Some(text);
        }
        if self.env.now >= deadline {
            let seconds = limits.max_duration_seconds.unwrap_or_default();
            self.freeze(RunBlocker {
                code: ContractErrorCode::BudgetExhausted,
                detail: format!(
                    "the run's maxDurationSeconds ({seconds}) ran out; unfinished work is blocked \
                     and the run claims no convergence"
                ),
                node_id: None,
                instance_id: None,
                budget: Some(BudgetShortfall {
                    unit: "seconds".to_string(),
                    remaining: Some(0.0),
                    reserved: 0.0,
                    available: Some(0.0),
                    required: seconds as f64,
                }),
            });
        }
    }

    /// The token budget while work RUNS: once what the run's sessions spent
    /// (or, while live, reserved) exceeds `maxCostTokens`, the run freezes —
    /// whatever is in flight only reports, and the run never converges over
    /// its budget. (Before each session is admitted, the binder checks that
    /// the session's estimate still fits.)
    fn check_cost(&mut self) {
        let Some(max) = self.definition.policies.resources.max_cost_tokens else {
            return;
        };
        let Some(used) = self.env.cost_tokens_used else {
            return;
        };
        if used <= max as f64 {
            return;
        }
        self.freeze(RunBlocker {
            code: ContractErrorCode::BudgetExhausted,
            detail: format!(
                "the run's sessions spent {used} tokens, past its maxCostTokens ({max}); \
                 unfinished work is blocked and the run claims no convergence"
            ),
            node_id: None,
            instance_id: None,
            budget: Some(BudgetShortfall {
                unit: "tokens".to_string(),
                remaining: Some(0.0),
                reserved: 0.0,
                available: Some(0.0),
                required: used,
            }),
        });
    }

    fn freeze(&mut self, blocker: RunBlocker) {
        if self.control.frozen.is_some() || self.control.outcome.is_some() {
            return;
        }
        self.event(
            RunEventKind::BudgetExhausted,
            blocker.instance_id.as_deref(),
            blocker.node_id.as_deref(),
            Some(blocker.detail.clone()),
        );
        self.doc.halted = Some(blocker.detail.clone());
        self.control.frozen = Some(blocker);
    }

    // -- completion -----------------------------------------------------------------

    /// Decide the run once its body decided: success goes through the
    /// completion policy, anything else fails the run. Returns whether it
    /// materialized or decided anything (another pass then follows).
    fn completion(&mut self) -> bool {
        if self.control.outcome.is_some() {
            return false;
        }
        let root = self.root_id();
        match self.doc.node(&root).map(|state| (state.status, state.error.clone())) {
            Some((NodeStatus::Succeeded, _)) => self.complete(),
            Some((status, error)) if status.is_terminal() => {
                let error = error.unwrap_or_else(|| {
                    ContractError::new(
                        ContractErrorCode::ExecutionFailed,
                        format!(
                            "the workflow's body ended {}",
                            wire_status(self.doc.node(&root).expect("present"))
                        ),
                    )
                });
                self.decide(PendingOutcome::Failed { error });
                true
            }
            _ => false,
        }
    }

    fn values(&self) -> Values<'_> {
        Values {
            run_id: &self.record.id,
            input: &self.record.input,
            nodes: &self.nodes,
            doc: &self.doc,
            metas: &self.metas,
        }
    }

    /// The body succeeded: evaluate the output, then the completion policy.
    fn complete(&mut self) -> bool {
        if self.control.frozen.is_some() {
            return false;
        }
        let output = match &self.definition.output {
            None => None,
            Some(expression) => match self.values().eval(expression, &[]) {
                Eval::Known(value) => Some(value),
                Eval::Unknown(why) => {
                    self.record_completion(CompletionEvidence {
                        policy: "output".into(),
                        gate: None,
                        passed: None,
                        detail: format!("the workflow's output is unknown ({why})"),
                        review: None,
                        gate_instance: None,
                    });
                    return false;
                }
            },
        };
        if let (Some(schema), Some(value)) = (&self.definition.output_schema, &output) {
            if let Err(violations) = crate::output_schema::validate(schema, value) {
                let error = ContractError::new(
                    ContractErrorCode::OutputSchemaViolation,
                    "the workflow's output does not satisfy its outputSchema",
                )
                .with_violations(crate::task_operations::contract_violations(violations));
                self.decide(PendingOutcome::Failed { error });
                return true;
            }
        }
        match self.definition.policies.completion.clone() {
            None => {
                self.record_completion(CompletionEvidence {
                    policy: "none".into(),
                    gate: None,
                    passed: Some(true),
                    detail: "the body completed; the definition declares no completion gate".into(),
                    review: None,
                    gate_instance: None,
                });
                self.decide(PendingOutcome::Succeeded { output });
                true
            }
            Some(CompletionPolicy::OutputPredicate { predicate }) => {
                let (passed, detail) = match self.values().eval(&predicate, &[]) {
                    Eval::Known(Value::Bool(passed)) => (
                        Some(passed),
                        if passed {
                            "the completion predicate holds".to_string()
                        } else {
                            "the body completed but the completion predicate is false".to_string()
                        },
                    ),
                    Eval::Known(other) => (
                        None,
                        format!(
                            "the completion predicate evaluated to {other}, which is neither true \
                             nor false; the run is blocked"
                        ),
                    ),
                    Eval::Unknown(why) => (
                        None,
                        format!("the completion predicate is unknown ({why}); the run is blocked"),
                    ),
                };
                self.record_completion(CompletionEvidence {
                    policy: "outputPredicate".into(),
                    gate: None,
                    passed,
                    detail: detail.clone(),
                    review: None,
                    gate_instance: None,
                });
                match passed {
                    Some(true) => self.decide(PendingOutcome::Succeeded { output }),
                    Some(false) => self.decide(PendingOutcome::Failed {
                        error: ContractError::new(ContractErrorCode::CompletionGateUnmet, detail),
                    }),
                    None => return false,
                }
                true
            }
            Some(CompletionPolicy::CommandGate { gate }) if gate == REVIEW_GATE => {
                let review = self.review_evidence();
                let passed = review.1;
                let review = review.0;
                let detail = if passed {
                    format!(
                        "{} distinct reviewers reported clean and none reported findings",
                        review.clean_reviewers.len()
                    )
                } else {
                    format!(
                        "only {} of the {MIN_CLEAN_INDEPENDENT_REVIEWERS} required clean reviewers \
                         reported, {} reported findings and {} are uncounted; a skipped, failed, \
                         cancelled, blocked or deferred review is never clean",
                        review.clean_reviewers.len(),
                        review.dirty_reviewers.len(),
                        review.uncounted_reviewers.len()
                    )
                };
                self.record_completion(CompletionEvidence {
                    policy: "commandGate".into(),
                    gate: Some(gate),
                    passed: Some(passed),
                    detail: detail.clone(),
                    review: Some(review),
                    gate_instance: None,
                });
                if passed {
                    self.decide(PendingOutcome::Succeeded { output });
                } else {
                    self.decide(PendingOutcome::Failed {
                        error: ContractError::new(ContractErrorCode::CompletionGateUnmet, detail),
                    });
                }
                true
            }
            Some(CompletionPolicy::CommandGate { gate }) => self.command_gate(&gate, output),
        }
    }

    fn record_completion(&mut self, evidence: CompletionEvidence) {
        if self.record.completion.as_ref() == Some(&evidence) {
            return;
        }
        self.event(
            RunEventKind::GateEvaluated,
            evidence.gate_instance.as_deref(),
            None,
            Some(evidence.detail.clone()),
        );
        self.record.completion = Some(evidence);
    }

    /// The `review` gate: the scheduler's review count over the reviewer
    /// session instances of the final round that reviewed anything. Only
    /// distinct reviewers that SUCCEEDED with a clean verdict count as
    /// clean; every other status is uncounted.
    fn review_evidence(&self) -> (ReviewGateEvidence, bool) {
        let reviewers: Vec<(&InstanceMeta, &NodeState)> = self
            .metas
            .values()
            .filter(|meta| meta.kind == "session" && meta.router.is_none())
            .filter_map(|meta| {
                let state = self.doc.node(&self.id(&meta.node_id, None, &meta.frames))?;
                (state.role == REVIEWER_ROLE).then_some((meta, state))
            })
            .collect();
        let round = reviewers.iter().map(|(meta, _)| meta.round).max();
        let counted: Vec<(&InstanceMeta, &NodeState)> =
            reviewers.into_iter().filter(|(meta, _)| Some(meta.round) == round).collect();
        let count = task_graph::count_reviews(counted.iter().map(|(_, state)| *state));
        let uncounted = count
            .uncounted
            .iter()
            .filter_map(|entry| {
                let (meta, state) = counted.iter().find(|(_, state)| state.id == entry.id)?;
                let status = wire_status(state);
                Some(UncountedReviewerEvidence {
                    instance_id: entry.id.clone(),
                    node_id: meta.node_id.clone(),
                    status,
                    reason: match status {
                        NodeInstanceStatus::Succeeded => {
                            "succeeded without a readable verdict".to_string()
                        }
                        status => format!("the review {status}; it is neither clean nor dirty"),
                    },
                })
            })
            .collect();
        let passed = count.passes();
        (
            ReviewGateEvidence {
                round,
                clean_reviewers: count.clean,
                dirty_reviewers: count.dirty,
                uncounted_reviewers: uncounted,
                required_clean_reviewers: MIN_CLEAN_INDEPENDENT_REVIEWERS,
            },
            passed,
        )
    }

    /// A command gate: the registered workflow command named by the gate runs
    /// as one more operation node of the document, after the body, with the
    /// run's output as input, and must answer `{passed}`.
    fn command_gate(&mut self, gate: &str, output: Option<Value>) -> bool {
        let root = self.root_id();
        let id = self.id(GATE_NODE_ID, None, &[]);
        if !self.metas.contains_key(&id) {
            let entry = Entry {
                deps: vec![root],
                guard: None,
            };
            return match self.materialize(
                GATE_NODE_ID,
                None,
                GATE_KIND,
                ExtendedKind::Operation {
                    operation: OperationKind::Workflow,
                },
                GATE_KIND,
                &[],
                &entry,
                None,
                0,
            ) {
                Ok(_) => true,
                Err(error) => {
                    self.decide(PendingOutcome::Failed { error });
                    true
                }
            };
        }
        let Some(state) = self.doc.node(&id).cloned() else {
            return false;
        };
        match state.status {
            NodeStatus::Succeeded => {
                let result = state.result.clone().unwrap_or(Value::Null);
                let passed = result.get("passed").and_then(Value::as_bool) == Some(true);
                let said = result
                    .get("detail")
                    .and_then(Value::as_str)
                    .map(|detail| format!(": {detail}"))
                    .unwrap_or_default();
                let detail = if passed {
                    format!("the '{gate}' gate passed{said}")
                } else {
                    format!("the '{gate}' gate refused the run{said}")
                };
                self.record_completion(CompletionEvidence {
                    policy: "commandGate".into(),
                    gate: Some(gate.to_string()),
                    passed: Some(passed),
                    detail: detail.clone(),
                    review: None,
                    gate_instance: Some(id),
                });
                if passed {
                    self.decide(PendingOutcome::Succeeded { output });
                } else {
                    self.decide(PendingOutcome::Failed {
                        error: ContractError::new(ContractErrorCode::CompletionGateUnmet, detail),
                    });
                }
                true
            }
            status if status.is_terminal() => {
                let error = state.error.clone().unwrap_or_else(|| {
                    ContractError::new(
                        ContractErrorCode::ExecutionFailed,
                        format!("the '{gate}' gate ended {}", wire_status(&state)),
                    )
                });
                let detail = format!("the '{gate}' gate could not decide: {error}");
                self.record_completion(CompletionEvidence {
                    policy: "commandGate".into(),
                    gate: Some(gate.to_string()),
                    passed: Some(false),
                    detail: detail.clone(),
                    review: None,
                    gate_instance: Some(id),
                });
                self.decide(PendingOutcome::Failed {
                    error: ContractError::new(ContractErrorCode::CompletionGateUnmet, detail),
                });
                true
            }
            _ => {
                if state.operation_id.is_some() {
                    self.record_completion(CompletionEvidence {
                        policy: "commandGate".into(),
                        gate: Some(gate.to_string()),
                        passed: None,
                        detail: format!("running the '{gate}' gate"),
                        review: None,
                        gate_instance: Some(id),
                    });
                }
                false
            }
        }
    }

    // -- settling the run -------------------------------------------------------------

    /// Record the run's terminal outcome; the scheduler stops everything
    /// still in flight first ([`task_graph::cancel_all`]) and [`Self::settle`]
    /// reports the outcome once nothing is.
    fn decide(&mut self, outcome: PendingOutcome) {
        if self.control.outcome.is_some() {
            return;
        }
        if let PendingOutcome::Cancelled { .. } = &outcome {
            self.event(RunEventKind::CancelRequested, None, None, None);
        }
        if !matches!(outcome, PendingOutcome::Succeeded { .. }) {
            let why = match &outcome {
                PendingOutcome::Cancelled { .. } => "the run was cancelled",
                _ => "the run failed",
            };
            task_graph::cancel_all(&mut self.doc, why);
        }
        self.control.outcome = Some(outcome);
        self.doc.halted = self.halt_reason();
    }

    /// Bring the run record up to date with this step: its budgets, its
    /// status and blockers, and — once nothing it admitted can still act —
    /// the terminal outcome it decided.
    fn settle(&mut self) {
        let limits = &self.definition.policies.resources;
        let in_flight = task_graph::operations_in_flight(&self.doc);
        let budgets = ah_rest_api_contract::workflow_run::RunBudgets {
            iterations_used: self.record.budgets.iterations_used,
            max_iterations: limits.max_iterations,
            running_operations: in_flight,
            max_concurrency: limits.max_concurrency,
            cost_tokens_used: self.env.cost_tokens_used,
            max_cost_tokens: limits.max_cost_tokens,
            deadline: self.record.budgets.deadline.clone(),
        };
        if budgets != self.record.budgets {
            self.record.budgets = budgets;
        }

        if let Some(outcome) = self.control.outcome.clone() {
            // An admitted operation that has not ended — being cancelled, or
            // not yet known to exist — can still act; the run is not over
            // until it ends.
            if in_flight > 0 {
                self.set_run_status(WorkflowRunStatus::Running, Vec::new());
                return;
            }
            let (status, output, error) = match outcome {
                PendingOutcome::Succeeded { output } => {
                    (WorkflowRunStatus::Succeeded, output, None)
                }
                PendingOutcome::Failed { error } => (WorkflowRunStatus::Failed, None, Some(error)),
                PendingOutcome::Cancelled { error } => {
                    (WorkflowRunStatus::Cancelled, None, Some(error))
                }
            };
            self.record.status = status;
            self.record.output = output;
            self.record.error = error.clone();
            self.record.blockers = Vec::new();
            self.record.settled_at = Some(self.now.clone());
            if let Some(round) = self.record.rounds.first_mut() {
                if round.settled_at.is_none() {
                    round.settled_at = Some(self.now.clone());
                    round.status = Some(match status {
                        WorkflowRunStatus::Succeeded => NodeInstanceStatus::Succeeded,
                        WorkflowRunStatus::Cancelled => NodeInstanceStatus::Cancelled,
                        _ => NodeInstanceStatus::Failed,
                    });
                }
            }
            self.event(
                RunEventKind::RunSettled,
                None,
                None,
                Some(match &error {
                    Some(error) => format!("{status}: {error}"),
                    None => status.to_string(),
                }),
            );
            return;
        }

        let mut blockers: Vec<RunBlocker> = Vec::new();
        for state in &self.doc.nodes {
            if state.status != NodeStatus::Blocked || state.cancel_requested {
                continue;
            }
            let node_id = self.metas.get(&state.id).map(|meta| meta.node_id.clone());
            let error = state.error.clone();
            blockers.push(RunBlocker {
                code: error
                    .as_ref()
                    .map(|error| error.error)
                    .unwrap_or(ContractErrorCode::ExecutionFailed),
                detail: error
                    .as_ref()
                    .map(|error| error.detail.clone())
                    .unwrap_or_else(|| format!("node instance {} is blocked", state.id)),
                node_id,
                instance_id: Some(state.id.clone()),
                budget: error.as_ref().and_then(|error| error.context.budget.clone()),
            });
        }
        let mut undecided = false;
        if let Some(completion) = &self.record.completion {
            if completion.passed.is_none() && completion.gate_instance.is_none() {
                undecided = true;
                blockers.push(RunBlocker {
                    code: ContractErrorCode::ConditionUnknown,
                    detail: completion.detail.clone(),
                    node_id: None,
                    instance_id: None,
                    budget: None,
                });
            }
        }
        if let Some(frozen) = self.control.frozen.clone() {
            blockers.insert(0, frozen);
        }
        let blocked =
            self.control.frozen.is_some() || undecided || !task_graph::can_progress(&self.doc);
        let status = if blocked {
            WorkflowRunStatus::Blocked
        } else {
            WorkflowRunStatus::Running
        };
        self.set_run_status(status, blockers);
    }

    fn set_run_status(&mut self, status: WorkflowRunStatus, blockers: Vec<RunBlocker>) {
        if self.record.status != status || self.record.blockers != blockers {
            self.record.status = status;
            self.record.blockers = blockers;
        }
    }
}

/// The points of a run's step where a replica that stops (or stalls) leaves
/// the run mid-step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunStepPoint {
    /// The step decided; nothing of it is committed yet. Another replica
    /// committing first makes this step's commit lose its swap.
    Decided,
    /// The step is committed; none of its effects (operations to create,
    /// cancel or preempt) is performed yet.
    Committed,
    /// One effect — an operation created (or replayed) for `instance` — is
    /// performed; the next step has not folded it yet.
    OperationStarted,
}

/// Test-support seam into a run's step, the counterpart of
/// [`crate::task_operations::OperationDispatchProbe`] for operations: a probe
/// the step awaits at each [`RunStepPoint`] lets a test hold one replica there
/// while another acts, or make it behave as a server that stopped there
/// ([`crate::task_operations::DispatchProbeAction::Abandon`]: it writes
/// nothing more for this advance and fails). Compiled with the
/// `test-support` feature, installed only by code
/// ([`crate::config::ServerConfig::workflow_run_probe`]).
#[cfg(feature = "test-support")]
#[async_trait::async_trait]
pub trait WorkflowRunProbe: Send + Sync + std::fmt::Debug {
    async fn reached(
        &self,
        point: RunStepPoint,
        run_id: &str,
        instance_id: Option<&str>,
    ) -> crate::task_operations::DispatchProbeAction;
}

/// A decision rendered for an event line, bounded.
pub(crate) fn truncate_json(value: &Value) -> String {
    let text = value.to_string();
    if text.len() <= 512 {
        return text;
    }
    let mut end = 512;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
#[path = "workflow_run_tests.rs"]
mod tests;
