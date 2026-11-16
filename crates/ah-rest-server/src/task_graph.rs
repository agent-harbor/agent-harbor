// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The plan as a durable document — `Task-Orchestration-SDK.md` §"Task graphs", M16.
//!
//! The Manager is stateless across invocations by design: it rebuilds its
//! situation from `readLoopState` and `readTaskSessions` on every wake-up. A
//! plan written as `await` and `Promise.all` cannot survive that, so a plan
//! becomes a DOCUMENT the server schedules.
//!
//! Everything in this module is pure except [`GraphDocument`]'s persistence,
//! which lives in `handlers::sdk`. That split is deliberate: the scheduling
//! rules — cycle rejection, skip propagation, the failure table, the
//! convergence count — are the part that has to be right, and they are all
//! unit-testable without a server.
//!
//! ## Three things a reader will get wrong
//!
//! **A node is not a pure function of its inputs.** Nodes are agent sessions
//! mutating a shared workspace. Two nodes with no edge between them are not
//! necessarily safe to run concurrently. Independence here means *no data
//! dependency*, not *no interference* — which is why `dependsOn` is the only
//! ordering primitive and why a node that must not overlap another needs an
//! edge even when it reads nothing from it.
//!
//! **A retry is not free.** `onFailure: retry` re-runs a session that may
//! already have pushed a commit or opened a PR. The default is [`OnFailure::Fail`]
//! for exactly that reason, and [`OnFailure::default`] is load-bearing rather
//! than an arbitrary choice of the least surprising word.
//!
//! **Iteration is a NEW graph, not a cycle.** A cycle is refused at submission
//! naming its own nodes ([`GraphError::Cycle`]); a Manager expresses another
//! round by submitting another graph. That keeps each round individually
//! inspectable and keeps the scheduler's termination argument trivial.

use ah_domain_types::convergence::{
    MIN_CLEAN_INDEPENDENT_REVIEWERS, ReviewerVerdict, count_clean_reviewers, meets_reviewer_floor,
};
use ah_domain_types::executor_features::RequiredFeature;
use ah_local_db::placement::UnmetFeatureReason;
use ah_rest_api_contract::SessionStatus;
use ah_rest_api_contract::workflow::{
    ContractError, ContractErrorCode, FailedBranchPolicy, JoinPolicy, OperationKind,
    OperationStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

/// `GET /sdk` reports this as `limits.graphNodes`. One advertised ceiling
/// bounds both graphs a task can submit: this session graph and a workflow
/// graph definition ([`WORKFLOW_GRAPH_MAX_NODES`]).
///
/// [`WORKFLOW_GRAPH_MAX_NODES`]: ah_rest_api_contract::workflow_graph::WORKFLOW_GRAPH_MAX_NODES
pub const MAX_GRAPH_NODES: usize = ah_rest_api_contract::workflow_graph::WORKFLOW_GRAPH_MAX_NODES;
/// `GET /sdk` reports this as `limits.graphDepth`. Depth is the node count of
/// the longest dependency chain, so a single node is depth 1; for a workflow
/// graph definition it is the nesting depth of its nodes
/// ([`WORKFLOW_GRAPH_MAX_DEPTH`]), under the same advertised number.
///
/// [`WORKFLOW_GRAPH_MAX_DEPTH`]: ah_rest_api_contract::workflow_graph::WORKFLOW_GRAPH_MAX_DEPTH
pub const MAX_GRAPH_DEPTH: usize = ah_rest_api_contract::workflow_graph::WORKFLOW_GRAPH_MAX_DEPTH;

/// Fields a node may NOT carry.
///
/// "Graph nodes inherit the task's infrastructure envelope; a node cannot name
/// an agent, model, executor or sandbox." The refusal is explicit rather than
/// a `deny_unknown_fields` because the message has to say WHICH knob was
/// reached for — and because M19 will add `requires` and `tier`, which are the
/// legitimate way to influence placement and must not be swept up here.
pub(crate) const FORBIDDEN_NODE_FIELDS: &[&str] = &[
    "agent",
    "agents",
    "model",
    "executor",
    "taskExecutor",
    "sandbox",
    "runtime",
    "llmProvider",
    "delivery",
    "output",
    "workspace",
    "fleet",
    // M17: spend is an infrastructure decision like the fleet or the model. The
    // ceiling is set at task creation and no SDK route raises it, so a node
    // declaring its own is refused here rather than silently dropped by serde —
    // the same reading as `agent`, for the same reason.
    "budget",
];

/// What a node's own failure means. `Task-Orchestration-SDK.md` §"Failure semantics".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnFailure {
    /// **Default.** The graph halts: running nodes finish, nothing new is
    /// admitted, and the Manager is woken with the failing node.
    #[default]
    Fail,
    /// Re-run up to `maxAttempts`, then apply `onExhausted`.
    Retry,
    /// Mark the node `skipped` and continue. Every transitive dependent is
    /// `skipped` too.
    Skip,
}

/// What an exhausted retry budget means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnExhausted {
    #[default]
    Fail,
    Skip,
}

/// One unit of work in the plan.
///
/// Note what is absent: no agent, no model, no executor, no sandbox. Those come
/// from the parent task's envelope, which is what makes a prompt-injected
/// Manager unable to escalate to hardware the user did not authorize. The
/// refusal is enforced in [`validate`] against [`FORBIDDEN_NODE_FIELDS`], not
/// merely implied by this struct's shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String,
    pub role: String,
    pub prompt: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub on_failure: OnFailure,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
    #[serde(default)]
    pub on_exhausted: OnExhausted,
    /// What this node NEEDS — never which machine to use (M19,
    /// `Task-Orchestration-SDK.md` §"Requirements, not resources").
    ///
    /// This is not a hole in the envelope above; it is the reason the envelope
    /// can be stated at all. An MSI must be built on Windows. A node that
    /// cannot say so does not become safe — it becomes one whose Windows build
    /// lands on Linux and whose failure is read as a code defect.
    ///
    /// Matched as a conjunction with the `requires` the TASK was created with,
    /// so it can only ever narrow the reachable set. Unsatisfiable ⇒ the node fails
    /// naming the missing feature, never a provisioned executor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<RequiredFeature>,
    /// Which class of agent this node deserves, resolved through the task's
    /// `agents[]` — `heavy`, not `o3`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// The versioned node union (graph schema version 2,
    /// [`EXTENDED_GRAPH_SCHEMA_VERSION`]): what a node is when it is NOT a
    /// legacy session node — a durable operation of another kind, a router
    /// or a join. Absent on every node of a legacy graph, which is the only
    /// kind `putGraph` accepts ([`parse_and_validate`] refuses the field), so
    /// a legacy graph reads back in exactly its legacy shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extended: Option<ExtendedNode>,
}

impl GraphNode {
    /// How many times this node may run in total. One, unless it retries.
    pub fn attempt_budget(&self) -> u32 {
        match self.on_failure {
            OnFailure::Retry => self.max_attempts.unwrap_or(2).max(1),
            _ => 1,
        }
    }
}

/// The plan. A set of nodes, their dependencies, and the schemas their
/// `outputSchema` `$ref`s resolve against.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskGraph {
    #[serde(default)]
    pub nodes: Vec<GraphNode>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub schemas: Map<String, Value>,
}

/// Where a node has got to.
///
/// `Succeeded`, `Failed`, `Skipped` and `Deferred` are terminal. `Deferred` is
/// admitted-but-unfunded — it exists here rather than in M17 because the
/// convergence gate has to exclude it, and a status the gate names but the type
/// system does not have is a status somebody will later add as a string.
///
/// `Blocked` and `Cancelled` exist for extended nodes only (graph schema
/// version 2): a node whose operation is blocked or deferred through its own
/// lifecycle, or whose input is unknown, is `blocked` (not terminal: it moves
/// once what blocks it changes); a node whose operation was cancelled, or a
/// join stopped because its outcome no longer mattered, is `cancelled`
/// (terminal). No legacy node ever reaches either.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
    Deferred,
    Blocked,
    Cancelled,
}

impl NodeStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Skipped | Self::Deferred | Self::Cancelled
        )
    }
}

/// The scheduler's record for one node.
///
/// `result` is `Option` and serialized with `skip_serializing_if`, which is the
/// literal implementation of "a `skipped` node's result is ABSENT, not empty or
/// `null`-shaped". A `null` would be a value a dependent could read; absence is
/// the only reading that makes [`render_prompt`] able to refuse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeState {
    pub id: String,
    pub role: String,
    pub status: NodeStatus,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Why this node could not be PLACED (M19).
    ///
    /// Typed rather than folded into `reason` because "unsatisfiable placement
    /// reaches the Manager as a TYPED error" is the deliverable: a Manager that
    /// has to regex a sentence to learn `os.windows` was missing is a Manager
    /// whose behaviour changes the day someone rewords the sentence. `reason`
    /// still names the features too, for a human reading the document.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmet: Vec<UnmetFeatureReason>,
    /// An extended operation node's operation: its id is derived from the
    /// node's key and scope, so it is recorded the moment the node is
    /// admitted — before the operation exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    /// What that operation itself reports while it is not running: `blocked`
    /// (placement, an ambiguous effect) or `deferred` (the task's spend
    /// ceiling). Both leave the node `blocked`; this says which.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_status: Option<OperationStatus>,
    /// An extended node's typed error: why it failed, was skipped or
    /// cancelled, or is blocked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ContractError>,
    /// What an extended router decided, or how a join resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Value>,
    /// The scheduler stopped needing this extended node while its operation
    /// may be live: the operation is being cancelled (or, if it was never
    /// created, preempted), and the node settles when the operation does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancel_requested: bool,
}

/// The durable document: the plan, where every node has got to, and whether
/// admission has stopped.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphDocument {
    /// `None` for a legacy graph (schema version 1, the only one `putGraph`
    /// writes, which therefore reads back in its legacy shape);
    /// [`EXTENDED_GRAPH_SCHEMA_VERSION`] for a document of extended nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    #[serde(default)]
    pub graph: TaskGraph,
    #[serde(default)]
    pub nodes: Vec<NodeState>,
    /// Why nothing new is being admitted. `None` means the graph is live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halted: Option<String>,
    /// The most extended OPERATION nodes in flight at once — admitted and not
    /// settled, blocked and deferred ones included, since each can resume —
    /// across every fan-out of the document. `None` is unbounded; further
    /// admissions PAUSE at the limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_in_flight: Option<u32>,
}

impl GraphDocument {
    /// A fresh document for a validated graph: every node `pending`.
    pub fn initial(graph: TaskGraph) -> Self {
        let nodes = graph
            .nodes
            .iter()
            .map(|node| NodeState {
                id: node.id.clone(),
                role: node.role.clone(),
                status: NodeStatus::Pending,
                depends_on: node.depends_on.clone(),
                attempts: 0,
                session_id: None,
                result: None,
                reason: None,
                unmet: Vec::new(),
                operation_id: None,
                operation_status: None,
                error: None,
                decision: None,
                cancel_requested: false,
            })
            .collect();
        Self {
            schema_version: None,
            graph,
            nodes,
            halted: None,
            max_in_flight: None,
        }
    }

    pub fn node(&self, id: &str) -> Option<&NodeState> {
        self.nodes.iter().find(|node| node.id == id)
    }

    fn node_mut(&mut self, id: &str) -> Option<&mut NodeState> {
        self.nodes.iter_mut().find(|node| node.id == id)
    }

    fn spec(&self, id: &str) -> Option<&GraphNode> {
        self.graph.nodes.iter().find(|node| node.id == id)
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Why a submitted graph was refused. Rendered as the `400` body.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphRejection {
    /// The machine-readable code. `graph_cycle` is the one the spec names
    /// explicitly; the rest follow its shape.
    pub error: &'static str,
    pub detail: String,
    /// Present only for `graph_cycle`, and it NAMES the cycle: a caller told
    /// only "your graph has a cycle" has to find it, and a scheduler that spins
    /// instead is the outcome this refusal exists to prevent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycle: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    Empty,
    TooManyNodes { count: usize },
    TooDeep { depth: usize, chain: Vec<String> },
    InvalidNode { node: String, detail: String },
    DuplicateId { node: String },
    UnknownDependency { node: String, dependency: String },
    SelfDependency { node: String },
    Cycle { cycle: Vec<String> },
    UnknownInput { node: String, dependency: String },
    InvalidOutputSchema { node: String, detail: String },
    NamesInfrastructure { node: String, field: String },
    UnresolvedSchemaRef { node: String, reference: String },
    UnsupportedKind { node: String },
}

impl GraphError {
    pub fn into_rejection(self) -> GraphRejection {
        match self {
            Self::Empty => GraphRejection {
                error: "graph_empty",
                detail: "a task graph must contain at least one node".to_string(),
                cycle: None,
                node: None,
            },
            Self::TooManyNodes { count } => GraphRejection {
                error: "graph_too_large",
                detail: format!("{count} nodes exceeds the graphNodes limit of {MAX_GRAPH_NODES}"),
                cycle: None,
                node: None,
            },
            Self::TooDeep { depth, chain } => GraphRejection {
                error: "graph_too_deep",
                detail: format!(
                    "dependency chain of {depth} exceeds the graphDepth limit of \
                     {MAX_GRAPH_DEPTH}: {}",
                    chain.join(" -> ")
                ),
                cycle: None,
                node: chain.last().cloned(),
            },
            Self::InvalidNode { node, detail } => GraphRejection {
                error: "graph_invalid_node",
                detail: format!("node '{node}': {detail}"),
                cycle: None,
                node: Some(node),
            },
            Self::DuplicateId { node } => GraphRejection {
                error: "graph_duplicate_node_id",
                detail: format!("node id '{node}' appears more than once"),
                cycle: None,
                node: Some(node),
            },
            Self::UnknownDependency { node, dependency } => GraphRejection {
                error: "graph_unknown_dependency",
                detail: format!(
                    "node '{node}' depends on '{dependency}', which is not in the graph"
                ),
                cycle: None,
                node: Some(node),
            },
            Self::SelfDependency { node } => GraphRejection {
                error: "graph_cycle",
                detail: format!("node '{node}' depends on itself"),
                cycle: Some(vec![node.clone(), node.clone()]),
                node: Some(node),
            },
            Self::Cycle { cycle } => GraphRejection {
                error: "graph_cycle",
                detail: format!(
                    "the graph is not acyclic: {}. Iteration is expressed by submitting a NEW \
                     graph for the next round, not by a cyclic one",
                    cycle.join(" -> ")
                ),
                node: cycle.first().cloned(),
                cycle: Some(cycle),
            },
            Self::UnknownInput { node, dependency } => GraphRejection {
                error: "graph_unknown_input",
                detail: format!(
                    "node '{node}' references inputs.{dependency}, but '{dependency}' is not one \
                     of its dependsOn entries — dependsOn binds the DATA as well as the order"
                ),
                cycle: None,
                node: Some(node),
            },
            Self::InvalidOutputSchema { node, detail } => GraphRejection {
                error: "graph_invalid_output_schema",
                detail: format!(
                    "node '{node}' declares an outputSchema that will not compile: {detail}"
                ),
                cycle: None,
                node: Some(node),
            },
            Self::NamesInfrastructure { node, field } => GraphRejection {
                error: "graph_node_names_infrastructure",
                detail: format!(
                    "node '{node}' names '{field}'. Graph nodes inherit the task's infrastructure \
                     envelope; a node cannot choose its agent, model, executor or sandbox"
                ),
                cycle: None,
                node: Some(node),
            },
            Self::UnsupportedKind { node } => GraphRejection {
                error: "graph_unsupported_node_kind",
                detail: format!(
                    "node '{node}' is an extended node (graph schema version \
                     {EXTENDED_GRAPH_SCHEMA_VERSION}); putGraph schedules session nodes, and other \
                     operation kinds run as workflow runs (startWorkflowRun)"
                ),
                cycle: None,
                node: Some(node),
            },
            Self::UnresolvedSchemaRef { node, reference } => GraphRejection {
                error: "graph_unresolved_schema_ref",
                detail: format!(
                    "node '{node}' references '{reference}', which the graph's schemas do not define"
                ),
                cycle: None,
                node: Some(node),
            },
        }
    }
}

/// Parse and validate a submitted graph body.
///
/// The infrastructure-envelope check happens on the RAW JSON, before typed
/// deserialization, because `serde` would otherwise silently drop an `agent`
/// field and the node would run the task's agent while its author believed it
/// had chosen one. Silently obeying is the failure mode; refusing is the
/// contract.
pub fn parse_and_validate(body: &Value) -> Result<TaskGraph, GraphError> {
    let raw_nodes =
        body.get("nodes")
            .and_then(Value::as_array)
            .ok_or_else(|| GraphError::InvalidNode {
                node: "<graph>".to_string(),
                detail: "a task graph body needs a `nodes` array".to_string(),
            })?;

    for raw in raw_nodes {
        let id = raw.get("id").and_then(Value::as_str).unwrap_or("<unnamed>").to_string();
        let Some(object) = raw.as_object() else {
            return Err(GraphError::InvalidNode {
                node: id,
                detail: "a node must be a JSON object".to_string(),
            });
        };
        for field in FORBIDDEN_NODE_FIELDS {
            if object.contains_key(*field) {
                return Err(GraphError::NamesInfrastructure {
                    node: id,
                    field: (*field).to_string(),
                });
            }
        }
        // A graph a Manager submits is a SESSION-only round (schema version
        // 1). The versioned node union is what a workflow run lowers its
        // other operation kinds into, through this same scheduler; refusing
        // it here, before anything launches, keeps `readGraph` of a submitted
        // graph in its legacy shape.
        if object.contains_key("extended") {
            return Err(GraphError::UnsupportedKind { node: id });
        }
    }

    let graph: TaskGraph =
        serde_json::from_value(body.clone()).map_err(|err| GraphError::InvalidNode {
            node: "<graph>".to_string(),
            detail: err.to_string(),
        })?;
    validate(&graph)?;
    Ok(graph)
}

/// Every structural rule, in the order whose error is most useful first.
pub fn validate(graph: &TaskGraph) -> Result<(), GraphError> {
    if graph.nodes.is_empty() {
        return Err(GraphError::Empty);
    }
    if graph.nodes.len() > MAX_GRAPH_NODES {
        return Err(GraphError::TooManyNodes {
            count: graph.nodes.len(),
        });
    }

    let mut seen = HashSet::new();
    for node in &graph.nodes {
        if node.id.trim().is_empty() {
            return Err(GraphError::InvalidNode {
                node: "<unnamed>".to_string(),
                detail: "a node needs a non-empty id".to_string(),
            });
        }
        if node.id.contains('.') {
            // `inputs.<depId>.<path>` is split on '.', so a dotted id would be
            // unaddressable from any dependent's template. Refusing at
            // submission beats an input that silently never resolves.
            return Err(GraphError::InvalidNode {
                node: node.id.clone(),
                detail: "a node id cannot contain '.', because inputs.<id>.<path> splits on it"
                    .to_string(),
            });
        }
        if !seen.insert(node.id.as_str()) {
            return Err(GraphError::DuplicateId {
                node: node.id.clone(),
            });
        }
        if node.prompt.trim().is_empty() {
            return Err(GraphError::InvalidNode {
                node: node.id.clone(),
                detail: "a node needs a non-empty prompt".to_string(),
            });
        }
        crate::handlers::sdk::validate_sub_session_role(&node.role).map_err(|_| {
            GraphError::InvalidNode {
                node: node.id.clone(),
                detail: format!("unsupported role '{}'", node.role),
            }
        })?;
        // Mirrors M15's `outputRepairAttempts` refusal: a knob that has no
        // meaning under the chosen policy is a caller mistake, and ignoring it
        // means the caller believes a bound is in force that is not.
        if node.max_attempts.is_some() && node.on_failure != OnFailure::Retry {
            return Err(GraphError::InvalidNode {
                node: node.id.clone(),
                detail: "maxAttempts has no meaning without onFailure: \"retry\"".to_string(),
            });
        }
    }

    for node in &graph.nodes {
        let mut deps = HashSet::new();
        for dependency in &node.depends_on {
            if dependency == &node.id {
                return Err(GraphError::SelfDependency {
                    node: node.id.clone(),
                });
            }
            if !seen.contains(dependency.as_str()) {
                return Err(GraphError::UnknownDependency {
                    node: node.id.clone(),
                    dependency: dependency.clone(),
                });
            }
            deps.insert(dependency.as_str());
        }

        // `dependsOn` binds DATA as well as order: a template naming an input
        // that is not a dependency could never resolve, so it is a 400 at
        // submission rather than an empty string at admission.
        for referenced in template_inputs(&node.prompt) {
            if !deps.contains(referenced.as_str()) {
                return Err(GraphError::UnknownInput {
                    node: node.id.clone(),
                    dependency: referenced,
                });
            }
        }

        if let Some(schema) = node.output_schema.as_ref() {
            let resolved = resolve_schema(schema, &graph.schemas).ok_or_else(|| {
                GraphError::UnresolvedSchemaRef {
                    node: node.id.clone(),
                    reference: schema
                        .get("$ref")
                        .and_then(Value::as_str)
                        .unwrap_or("$ref")
                        .to_string(),
                }
            })?;
            // Compiled HERE, where the caller declared it — an unusable schema
            // is a 400 against the author of the plan, not a failure charged to
            // the session that obeyed it. Same rule M15 applies at spawn.
            crate::output_schema::compile(&resolved).map_err(|err| {
                GraphError::InvalidOutputSchema {
                    node: node.id.clone(),
                    detail: err,
                }
            })?;
        }
    }

    detect_cycle(graph)?;
    check_depth(graph)?;
    Ok(())
}

/// Resolve `{"$ref": "#/schemas/Name"}` against the graph's own `schemas` map.
///
/// One level, deliberately: the `$ref` exists so several nodes can share one
/// declaration, not so a graph can carry a schema registry.
pub fn resolve_schema(schema: &Value, schemas: &Map<String, Value>) -> Option<Value> {
    let Some(reference) = schema.get("$ref").and_then(Value::as_str) else {
        return Some(schema.clone());
    };
    let name = reference.strip_prefix("#/schemas/")?;
    schemas.get(name).cloned()
}

/// Depth-first search that reports the ACTUAL cycle, not merely its existence.
fn detect_cycle(graph: &TaskGraph) -> Result<(), GraphError> {
    #[derive(Clone, Copy, PartialEq)]
    enum Colour {
        White,
        Grey,
        Black,
    }

    let index: HashMap<&str, &GraphNode> =
        graph.nodes.iter().map(|node| (node.id.as_str(), node)).collect();
    let mut colour: HashMap<&str, Colour> = index.keys().map(|id| (*id, Colour::White)).collect();
    let mut stack: Vec<&str> = Vec::new();

    fn visit<'a>(
        id: &'a str,
        index: &HashMap<&'a str, &'a GraphNode>,
        colour: &mut HashMap<&'a str, Colour>,
        stack: &mut Vec<&'a str>,
    ) -> Result<(), Vec<String>> {
        match colour.get(id).copied().unwrap_or(Colour::White) {
            Colour::Black => return Ok(()),
            Colour::Grey => {
                // The cycle is the tail of the stack from the first sighting of
                // `id`, closed back onto `id` so a reader can follow the loop.
                let start = stack.iter().position(|entry| *entry == id).unwrap_or(0);
                let mut cycle: Vec<String> = stack[start..].iter().map(|s| s.to_string()).collect();
                cycle.push(id.to_string());
                return Err(cycle);
            }
            Colour::White => {}
        }
        colour.insert(id, Colour::Grey);
        stack.push(id);
        if let Some(node) = index.get(id) {
            for dependency in &node.depends_on {
                if let Some((key, _)) = index.get_key_value(dependency.as_str()) {
                    visit(key, index, colour, stack)?;
                }
            }
        }
        stack.pop();
        colour.insert(id, Colour::Black);
        Ok(())
    }

    // Iterate in declaration order so the reported cycle is stable across runs
    // — a 400 body that varies between identical submissions is not testable.
    for node in &graph.nodes {
        let (key, _) = index.get_key_value(node.id.as_str()).expect("indexed");
        visit(key, &index, &mut colour, &mut stack).map_err(|cycle| GraphError::Cycle { cycle })?;
    }
    Ok(())
}

/// Longest dependency chain, in nodes. Only called once acyclicity holds.
fn check_depth(graph: &TaskGraph) -> Result<(), GraphError> {
    let index: HashMap<&str, &GraphNode> =
        graph.nodes.iter().map(|node| (node.id.as_str(), node)).collect();
    let mut memo: HashMap<&str, (usize, Vec<String>)> = HashMap::new();

    fn depth_of<'a>(
        id: &'a str,
        index: &HashMap<&'a str, &'a GraphNode>,
        memo: &mut HashMap<&'a str, (usize, Vec<String>)>,
    ) -> (usize, Vec<String>) {
        if let Some(cached) = memo.get(id) {
            return cached.clone();
        }
        let node = index.get(id).expect("indexed");
        let mut best = (1usize, vec![id.to_string()]);
        for dependency in &node.depends_on {
            if let Some((key, _)) = index.get_key_value(dependency.as_str()) {
                let (depth, mut chain) = depth_of(key, index, memo);
                if depth + 1 > best.0 {
                    chain.push(id.to_string());
                    best = (depth + 1, chain);
                }
            }
        }
        memo.insert(id, best.clone());
        best
    }

    for node in &graph.nodes {
        let (key, _) = index.get_key_value(node.id.as_str()).expect("indexed");
        let (depth, chain) = depth_of(key, &index, &mut memo);
        if depth > MAX_GRAPH_DEPTH {
            return Err(GraphError::TooDeep { depth, chain });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Prompt templates: `dependsOn` binds data, not just order
// ---------------------------------------------------------------------------

/// Why a prompt could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateError {
    /// The dependency produced NOTHING. This is the `skipped`-node case, and
    /// the whole reason a skipped result is absent rather than `null`: an empty
    /// string here would let a reviewer review nothing and report it clean.
    AbsentResult { dependency: String },
    /// The dependency's result exists but has no such path.
    MissingPath { dependency: String, path: String },
    /// The template names something that is not a dependency. Refused at
    /// submission by [`validate`]; reachable here only if a document was
    /// hand-edited on disk.
    NotADependency { dependency: String },
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AbsentResult { dependency } => write!(
                f,
                "inputs.{dependency} has no result: '{dependency}' produced nothing, so there is \
                 nothing for this node to read"
            ),
            Self::MissingPath { dependency, path } => write!(
                f,
                "inputs.{dependency}.{path} is not present in {dependency}'s result"
            ),
            Self::NotADependency { dependency } => {
                write!(
                    f,
                    "inputs.{dependency} is not one of this node's dependsOn entries"
                )
            }
        }
    }
}

/// Every `<depId>` a prompt reads through `inputs.`.
///
/// Non-`inputs.` mustaches are left alone: a prompt may legitimately contain
/// braces, and this is a data binding, not a general template language.
pub fn template_inputs(prompt: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (_, expression) in mustaches(prompt) {
        if let Some(reference) = expression.strip_prefix("inputs.") {
            let dependency = reference.split('.').next().unwrap_or_default();
            if !dependency.is_empty() {
                found.insert(dependency.to_string());
            }
        }
    }
    found
}

/// `(span, trimmed expression)` for every `{{ ... }}` in `prompt`.
fn mustaches(prompt: &str) -> Vec<((usize, usize), String)> {
    let bytes = prompt.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if let Some(rel) = prompt[i + 2..].find("}}") {
                let end = i + 2 + rel + 2;
                out.push(((i, end), prompt[i + 2..i + 2 + rel].trim().to_string()));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Substitute `inputs.<depId>[.path]` from the dependencies' validated results.
///
/// `results` holds ONLY dependencies that succeeded AND recorded a result. A
/// dependency that is absent from the map is an [`TemplateError::AbsentResult`]
/// — never an empty string, which is the substitution that would let a whole
/// review round be conducted against nothing.
pub fn render_prompt(
    node: &GraphNode,
    results: &HashMap<String, Value>,
) -> Result<String, TemplateError> {
    let dependencies: HashSet<&str> = node.depends_on.iter().map(String::as_str).collect();
    let mut rendered = String::with_capacity(node.prompt.len());
    let mut cursor = 0usize;

    for ((start, end), expression) in mustaches(&node.prompt) {
        let Some(reference) = expression.strip_prefix("inputs.") else {
            continue;
        };
        let mut segments = reference.split('.');
        let dependency = segments.next().unwrap_or_default().to_string();
        if !dependencies.contains(dependency.as_str()) {
            return Err(TemplateError::NotADependency { dependency });
        }
        let Some(result) = results.get(&dependency) else {
            return Err(TemplateError::AbsentResult { dependency });
        };

        let path: Vec<&str> = segments.collect();
        let mut value = result;
        for segment in &path {
            value = match value.get(*segment) {
                Some(next) => next,
                None => {
                    return Err(TemplateError::MissingPath {
                        dependency,
                        path: path.join("."),
                    });
                }
            };
        }

        rendered.push_str(&node.prompt[cursor..start]);
        rendered.push_str(&render_value(value));
        cursor = end;
    }
    rendered.push_str(&node.prompt[cursor..]);
    Ok(rendered)
}

/// A string interpolates as itself; anything else as compact JSON. A quoted
/// string inside a prompt reads as a quotation, not as the value.
fn render_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Scheduling
// ---------------------------------------------------------------------------

/// What the server observed about the session a node was bound to.
#[derive(Debug, Clone)]
pub struct ObservedSession {
    pub status: SessionStatus,
    /// The session's validated `sdk.result`, when it recorded one.
    pub result: Option<Value>,
}

/// A node the scheduler wants started, with its prompt already rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    pub node_id: String,
    pub role: String,
    pub prompt: String,
    pub output_schema: Option<Value>,
    /// The node's own placement requirements, carried through to the spawn
    /// path so a node is placed by the SAME code a `spawnSession` call is.
    pub requires: Vec<RequiredFeature>,
    /// The node's tier, resolved against the task's `agents[]` at spawn.
    pub tier: Option<String>,
}

/// Fold observed session outcomes into node states and return what may start.
///
/// Pure: it mutates the document and reports admissions, but touches no store.
/// That is what makes the failure table testable without a server, and it is
/// also why this can safely run on every `readGraph` — a stateless Manager's
/// wake-up is precisely when the plan should be advanced.
pub fn reconcile(
    document: &mut GraphDocument,
    observed: &HashMap<String, ObservedSession>,
) -> Vec<Admission> {
    let operations = HashMap::new();
    let refusals = HashMap::new();
    reconcile_with(
        document,
        &Observations {
            sessions: observed,
            operations: &operations,
            refusals: &refusals,
        },
        &mut LegacyOnly,
    )
    .admissions
}

/// The scheduler's one pass over a document of legacy AND extended nodes:
/// fold what the bound sessions and operations got to into the node states,
/// propagate exclusions and resolve joins (cancelling what a resolved join no
/// longer needs), then admit what became ready — legacy session nodes by
/// rendering their prompts, extended nodes through `binder`, at most
/// [`GraphDocument::max_in_flight`] operations in flight.
///
/// A router decides the moment it is admitted, and what it decided can make
/// further nodes ready (or skip a branch), so a document with extended nodes
/// is driven to a fixed point here; a legacy document makes exactly the one
/// admission pass it always made. Returns the admissions and the effects the
/// document now owes ([`Reconciliation`]).
pub fn reconcile_with(
    document: &mut GraphDocument,
    observed: &Observations<'_>,
    binder: &mut dyn NodeBinder,
) -> Reconciliation {
    settle_running_nodes(document, observed.sessions);
    settle_operations(document, observed);
    let mut admissions = Vec::new();
    let mut extended_admitted = Vec::new();
    // Bounded: every round that continues decided at least one router, and
    // a router decides once.
    for _ in 0..=document.nodes.len() {
        propagate_exclusions(document);
        resolve_extended(document);
        if document.halted.is_some() {
            break;
        }
        if admissions.is_empty() {
            admissions = admit_ready_nodes(document);
        }
        let pass = admit_extended(document, binder);
        extended_admitted.extend(pass.admitted);
        if !pass.decided {
            break;
        }
    }
    // A halt (or a refusal) mid-pass still owes the resolution of what the
    // pass settled. A legacy document keeps its one pass: what this one
    // excluded propagates on the next.
    if document.schema_version.is_some() {
        resolve_extended(document);
    }
    let effects = owed_effects(document, observed);
    Reconciliation {
        admissions,
        admitted: extended_admitted,
        effects,
    }
}

fn settle_running_nodes(document: &mut GraphDocument, observed: &HashMap<String, ObservedSession>) {
    let running: Vec<String> = document
        .nodes
        .iter()
        .filter(|node| node.status == NodeStatus::Running)
        .filter(|node| document.spec(&node.id).is_some_and(|spec| spec.extended.is_none()))
        .map(|node| node.id.clone())
        .collect();

    for id in running {
        let session_id =
            document.node(&id).and_then(|node| node.session_id.clone()).unwrap_or_default();
        let Some(session) = observed.get(&session_id) else {
            continue;
        };
        match &session.status {
            SessionStatus::Completed => {
                if let Some(node) = document.node_mut(&id) {
                    node.status = NodeStatus::Succeeded;
                    node.result = session.result.clone();
                    node.reason = None;
                }
            }
            // Every OTHER terminal status fails the node, including the two
            // resource-axis ones. That is a change of behaviour with a
            // reason: this arm used to be a four-variant list under a
            // catch-all `_ => {}`, so a session that ended in a status this
            // match did not name left its node `Running` forever and the
            // scheduler never admitted anything downstream of it. A node
            // whose session reached `finished` or `reclaimed` without ever
            // reporting a result has not succeeded, and failing it is what
            // lets the graph's own `onFailure` policy decide.
            status if status.is_terminal() => {
                let reason = format!("session {session_id} ended {}", session.status);
                fail_node(document, &id, reason);
            }
            _ => {}
        }
    }
}

/// Apply a node's own `onFailure` policy. The one place the failure table lives.
///
/// **Public because the failure table must have exactly one entrance.** M16's
/// verification found the second one: a node whose `create_sub_session` ERRORED
/// was routed to [`mark_deferred`], despite the comment beside it claiming it
/// went through this table. A spawn failure is not a funding failure, and
/// calling it one converts a `fail` halt into a silent continue. The scheduler
/// in `handlers::sdk::advance_graph` now calls this for every failure that is
/// not a budget refusal.
pub fn fail_node(document: &mut GraphDocument, id: &str, reason: String) {
    let Some(spec) = document.spec(id).cloned() else {
        return;
    };
    let budget = spec.attempt_budget();
    let attempts = document.node(id).map(|node| node.attempts).unwrap_or(0);

    match spec.on_failure {
        OnFailure::Fail => {
            if let Some(node) = document.node_mut(id) {
                node.status = NodeStatus::Failed;
                node.reason = Some(reason.clone());
                node.result = None;
            }
            // The graph halts: running nodes are left to finish, nothing new is
            // admitted, and the Manager is woken with the failing node.
            document.halted = Some(format!(
                "node '{id}' failed ({reason}); onFailure is \"fail\""
            ));
        }
        OnFailure::Retry => {
            if attempts < budget {
                if let Some(node) = document.node_mut(id) {
                    node.status = NodeStatus::Pending;
                    node.session_id = None;
                    node.result = None;
                    node.reason = Some(format!("{reason}; retrying (attempt {attempts}/{budget})"));
                }
            } else {
                match spec.on_exhausted {
                    OnExhausted::Fail => {
                        if let Some(node) = document.node_mut(id) {
                            node.status = NodeStatus::Failed;
                            node.result = None;
                            node.reason = Some(format!("{reason}; exhausted {budget} attempts"));
                        }
                        document.halted = Some(format!(
                            "node '{id}' exhausted {budget} attempts ({reason}); onExhausted is \
                             \"fail\""
                        ));
                    }
                    OnExhausted::Skip => skip_node(
                        document,
                        id,
                        format!("{reason}; exhausted {budget} attempts, onExhausted is \"skip\""),
                    ),
                }
            }
        }
        OnFailure::Skip => skip_node(document, id, reason),
    }
}

/// A node that could not be PLACED, with the features nobody advertises.
///
/// A separate entrance to the same table rather than a separate outcome: an
/// unplaceable node is a node failure and obeys its own `onFailure`, exactly
/// like a node whose session crashed. What is different is that the Manager is
/// told WHICH feature was missing, in a field it can read rather than a
/// sentence it has to parse — which is the difference between "ask the user to
/// enrol a Windows host" and "retry and hope".
pub fn fail_unplaceable(document: &mut GraphDocument, id: &str, unmet: Vec<UnmetFeatureReason>) {
    let named = unmet
        .iter()
        .map(|reason| format!("{} ({})", reason.name.as_str(), reason.reason))
        .collect::<Vec<_>>()
        .join("; ");
    fail_node(
        document,
        id,
        format!("no executor in this task's fleet satisfies its requirements: {named}"),
    );
    if let Some(node) = document.node_mut(id) {
        node.unmet = unmet;
    }
}

fn skip_node(document: &mut GraphDocument, id: &str, reason: String) {
    if let Some(node) = document.node_mut(id) {
        node.status = NodeStatus::Skipped;
        node.reason = Some(reason);
        // ABSENT, not empty: nothing downstream may read a value this node
        // never produced.
        node.result = None;
        node.session_id = None;
    }
}

/// A skip — or a DEFERRAL — reaches every transitive dependent.
///
/// "A dependent that could tolerate the absence would have had to say so; since
/// it cannot, propagating the skip is the only safe reading."
///
/// **`deferred` propagates for exactly the same reason (M17).** M16 walked
/// `skipped` only, so a dependent of an unfunded node stayed `pending` forever:
/// `admit_ready_nodes` requires every dependency `succeeded`, and nothing ever
/// moved it. The reproduction was `impl` succeeded, `review-a` deferred, and
/// `decide` depending on `review-a` — nothing admitted, `decide` pending
/// permanently, and the gate reporting `converged=false stalled=false`. No
/// convergence was manufactured, but "the gate stalls and reports why" held only
/// while the excluded nodes were LEAVES.
///
/// The dependent inherits the BLOCKING status rather than a generic one, so a
/// Manager reading the plan can tell a graph that ran out of money (retry when
/// the user raises the ceiling) from one whose work was skipped (that work is
/// not coming back). `failed` is deliberately NOT in this table: it halts
/// admission instead, which is a stronger statement than propagation.
fn propagate_exclusions(document: &mut GraphDocument) {
    let mut queue: VecDeque<String> = document
        .nodes
        .iter()
        .filter(|node| matches!(node.status, NodeStatus::Skipped | NodeStatus::Deferred))
        .map(|node| node.id.clone())
        .collect();
    let mut seen: HashSet<String> = queue.iter().cloned().collect();

    while let Some(blocker) = queue.pop_front() {
        let Some(status) = document.node(&blocker).map(|node| node.status) else {
            continue;
        };
        let word = match status {
            NodeStatus::Deferred => "deferred",
            _ => "skipped",
        };
        // Extended dependents follow their own rules ([`resolve_extended`]):
        // a join absorbs an excluded branch by its policy.
        let dependents: Vec<String> = document
            .nodes
            .iter()
            .filter(|node| {
                !node.status.is_terminal() && node.depends_on.iter().any(|dep| dep == &blocker)
            })
            .filter(|node| document.spec(&node.id).is_some_and(|spec| spec.extended.is_none()))
            .map(|node| node.id.clone())
            .collect();
        for dependent in dependents {
            if let Some(node) = document.node_mut(&dependent) {
                node.status = status;
                node.reason = Some(format!("dependency '{blocker}' was {word}"));
                node.result = None;
                node.session_id = None;
            }
            if seen.insert(dependent.clone()) {
                queue.push_back(dependent);
            }
        }
    }
}

fn admit_ready_nodes(document: &mut GraphDocument) -> Vec<Admission> {
    let ready: Vec<String> = document
        .nodes
        .iter()
        .filter(|node| node.status == NodeStatus::Pending)
        .filter(|node| document.spec(&node.id).is_some_and(|spec| spec.extended.is_none()))
        .filter(|node| {
            node.depends_on.iter().all(|dependency| {
                document.node(dependency).is_some_and(|dep| dep.status == NodeStatus::Succeeded)
            })
        })
        .map(|node| node.id.clone())
        .collect();

    let mut admissions = Vec::new();
    for id in ready {
        let Some(spec) = document.spec(&id).cloned() else {
            continue;
        };
        let mut results = HashMap::new();
        for dependency in &spec.depends_on {
            if let Some(state) = document.node(dependency) {
                if let Some(result) = state.result.clone() {
                    results.insert(dependency.clone(), result);
                }
            }
        }
        match render_prompt(&spec, &results) {
            Ok(prompt) => {
                let schema = spec
                    .output_schema
                    .as_ref()
                    .and_then(|schema| resolve_schema(schema, &document.graph.schemas));
                admissions.push(Admission {
                    node_id: id,
                    role: spec.role.clone(),
                    prompt,
                    output_schema: schema,
                    requires: spec.requires.clone(),
                    tier: spec.tier.clone(),
                });
            }
            Err(err) => {
                // A template that cannot resolve is a node failure, routed
                // through the SAME policy table as a session failure. It is not
                // silently rendered as an empty string, which is the deliverable.
                fail_node(
                    document,
                    &id,
                    format!("prompt could not be rendered: {err}"),
                );
            }
        }
    }
    admissions
}

/// Record that an admitted node has been started.
pub fn mark_started(document: &mut GraphDocument, node_id: &str, session_id: &str) {
    if let Some(node) = document.node_mut(node_id) {
        node.status = NodeStatus::Running;
        node.session_id = Some(session_id.to_string());
        node.attempts += 1;
        node.reason = None;
        // A node that started HAS been placed, so any earlier `unmet` is
        // history. Leaving it would let a retried node that succeeded still
        // report `os.windows` as unmet, which a Manager reading the typed
        // field rather than the prose would act on.
        node.unmet.clear();
    }
}

/// May this task afford to start this node?
///
/// **A per-node veto, above and beyond the ledger.** The real spend check lives
/// in `handlers::sdk::create_sub_session`, because EVERY route that starts work
/// goes through it — `spawnSession` as well as this scheduler — and a second
/// copy of the admission rule would eventually decide differently. This hook
/// stays because it is the injectable seam: a test (or a future placement
/// policy) can refuse to fund one node without moving the whole ledger.
///
/// `deferred` is "admitted but unfunded", and the convergence gate has to
/// exclude it — budget exhaustion arrives late in a long campaign, precisely
/// when the temptation to accept a thinner review is highest.
#[async_trait::async_trait]
pub trait AdmissionFunding: Send + Sync + std::fmt::Debug {
    /// `Ok(())` to start the node, `Err(reason)` to defer it.
    async fn may_admit(&self, task_id: &str, node_id: &str) -> Result<(), String>;
}

/// No per-node veto. The ledger in `create_sub_session` still applies.
#[derive(Debug, Default, Clone, Copy)]
pub struct AlwaysFunded;

#[async_trait::async_trait]
impl AdmissionFunding for AlwaysFunded {
    async fn may_admit(&self, _task_id: &str, _node_id: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Record that an admitted node could not be FUNDED.
///
/// `deferred` is terminal for this graph: the node was admitted and then not
/// paid for, which is a different fact from failing, and the convergence gate
/// has to be able to tell them apart.
///
/// **`deferred` means unfunded, and only unfunded (M17).** The one other caller
/// this used to have — a node whose `create_sub_session` errored for any reason
/// at all — now goes through [`fail_node`], which is the `onFailure` table it
/// was documented to go through all along. A spawn failure routed here turned a
/// `fail` halt into a silent continue.
pub fn mark_deferred(document: &mut GraphDocument, node_id: &str, reason: &str) {
    if let Some(node) = document.node_mut(node_id) {
        node.status = NodeStatus::Deferred;
        node.reason = Some(reason.to_string());
        node.result = None;
        node.session_id = None;
    }
}

/// [`mark_deferred`] for a node a spend cap refused, with the typed refusal.
///
/// The node reads `deferred` with `error: { error: "budget_exhausted", ... }`
/// beside its `reason` (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item
/// 3), so a Manager tells a node waiting for budget from one deferred for any
/// other reason by the code, not by parsing the sentence. `error` is the
/// refusal with the node named.
pub fn mark_budget_deferred(document: &mut GraphDocument, node_id: &str, error: &ContractError) {
    mark_deferred(document, node_id, &error.detail);
    if let Some(node) = document.node_mut(node_id) {
        node.error = Some(error.clone().with_node(node_id.to_string()));
    }
}

/// Campaign-wide pause on a hierarchical budget trip
/// (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 3).
///
/// Every node not yet started (`pending`) is deferred with the budget refusal
/// `error` ([`mark_budget_deferred`]), so nothing new is admitted until the
/// campaign is topped up. Running nodes are left alone: they finish their
/// turns, and the turn gate refuses their next one. Returns how many nodes
/// were deferred.
pub fn defer_unstarted(document: &mut GraphDocument, error: &ContractError) -> usize {
    let pending: Vec<String> = document
        .nodes
        .iter()
        .filter(|node| node.status == NodeStatus::Pending)
        .map(|node| node.id.clone())
        .collect();
    for id in &pending {
        mark_budget_deferred(document, id, error);
    }
    pending.len()
}

// ---------------------------------------------------------------------------
// The versioned node union (graph schema version 2)
// ---------------------------------------------------------------------------
//
// `specs/Graph-Workflows.md` §"Lowering and durable execution": session-only
// rounds use `putGraph`; other operation kinds go through THIS scheduler as a
// versioned node union. A workflow run (`crate::workflow_run`) lowers its
// structured control into documents of these nodes, round by round, and this
// scheduler — the same `reconcile` — decides everything a schedule decides:
// which node is ready (its dependencies, its guard, the in-flight limit), how
// a join resolves, what a resolved join or a stopped run no longer needs
// (cancelled), and what is owed to the operations the nodes run as. The run
// layer only materializes rounds (a for-each's items, a repeat's next
// iteration) and keeps run-level records; it schedules nothing.

/// The schema version of a legacy graph: session nodes only, the shape
/// `putGraph` accepts and `readGraph` returns.
pub const LEGACY_GRAPH_SCHEMA_VERSION: u32 = 1;

/// The schema version of a document whose nodes use the versioned node
/// union ([`ExtendedNode`]). Projections of such documents declare it.
pub const EXTENDED_GRAPH_SCHEMA_VERSION: u32 =
    ah_rest_api_contract::workflow_run::WORKFLOW_RUN_GRAPH_SCHEMA_VERSION;

/// What an extended node is, beyond its `id` and `dependsOn`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtendedNode {
    #[serde(flatten)]
    pub kind: ExtendedKind,
    /// The name decisions and reasons use for the node (a workflow's logical
    /// node id); its `id` is its unique identity in the document.
    pub label: String,
    /// Admit the node only if the router named here decided `branch`
    /// (its decision's `test`); otherwise the node is skipped — the branch a
    /// condition did not take never runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<Guard>,
}

/// The kinds of the versioned node union.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ExtendedKind {
    /// A durable operation of the task (`session`, `script`, `workflow`,
    /// `integration`, `wait`): admitted by recording its derived operation id,
    /// settled by what that operation reports.
    Operation { operation: OperationKind },
    /// Decides, without running anything, when it is admitted: its decision
    /// (rendered by the [`NodeBinder`]) is its result. An unknown input
    /// BLOCKS it — it never decides on a guess.
    Router,
    /// Joins its dependencies by `join`. Never admitted: it resolves as soon
    /// as its dependencies decide it. `expanding` holds it open while the run
    /// that owns the document is still materializing the dependencies it
    /// joins (a for-each's items, a repeat's iterations).
    Join {
        join: JoinPolicy,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        expanding: bool,
    },
}

/// A node's admission condition on a router's decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Guard {
    pub router: String,
    pub branch: bool,
}

/// What one durable operation has got to, as the scheduler reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservedOperation {
    pub status: OperationStatus,
    pub result: Option<Value>,
    pub error: Option<ContractError>,
    pub attempts: u32,
    pub session_id: Option<String>,
}

/// Everything one pass observes: the sessions legacy nodes are bound to, the
/// operations extended nodes are bound to (by operation id), and the
/// creations the operation API refused (by node id).
#[derive(Debug, Clone, Copy)]
pub struct Observations<'a> {
    pub sessions: &'a HashMap<String, ObservedSession>,
    pub operations: &'a HashMap<String, ObservedOperation>,
    pub refusals: &'a HashMap<String, ContractError>,
}

/// What admitting an extended node means right now, as the document's owner
/// renders it ([`NodeBinder::bind`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Binding {
    /// An operation node is admitted: this is its derived operation id, which
    /// the scheduler records before the operation exists.
    Admit { operation_id: String },
    /// A router decided this.
    Decided(Value),
    /// Not yet: something the node needs does not exist yet. It stays
    /// pending.
    NotYet,
    /// An input is unknown: the node is BLOCKED (re-evaluated every pass).
    Unknown(ContractError),
    /// The node can never run: it fails.
    Invalid(ContractError),
    /// A budget refuses the node: admission halts with this reason, and the
    /// node stays pending.
    Refused(ContractError),
}

/// Renders the extended nodes of a document: an operation node's request
/// (and derived id), a router's decision. The scheduler decides WHEN a node
/// is admitted; the binder only says what admitting it means.
pub trait NodeBinder {
    fn bind(&mut self, document: &GraphDocument, node: &GraphNode) -> Binding;
}

/// The binder of a legacy document, which has no extended nodes to bind.
#[derive(Debug, Default, Clone, Copy)]
pub struct LegacyOnly;

impl NodeBinder for LegacyOnly {
    fn bind(&mut self, _document: &GraphDocument, node: &GraphNode) -> Binding {
        Binding::Invalid(ContractError::new(
            ContractErrorCode::UnsupportedOperationKind,
            format!(
                "node '{}' is an extended node and this document has no binder for it",
                node.id
            ),
        ))
    }
}

/// What a document owes the operations its extended nodes run as, after a
/// pass: create (or replay) the operations of admitted nodes that do not
/// exist yet (`ensure`, node ids), cancel live operations nothing needs any
/// more (`cancel`, operation ids), and make sure the operation of a node
/// that was admitted, then stopped before its operation was seen, ends
/// cancelled without starting (`preempt`, node ids).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwedEffects {
    pub ensure: Vec<String>,
    pub cancel: Vec<String>,
    pub preempt: Vec<String>,
}

/// What one [`reconcile_with`] pass did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reconciliation {
    /// Legacy session nodes to spawn.
    pub admissions: Vec<Admission>,
    /// Extended operation nodes admitted by this pass.
    pub admitted: Vec<String>,
    pub effects: OwedEffects,
}

impl GraphDocument {
    /// An empty document of extended nodes.
    pub fn extended(max_in_flight: Option<u32>) -> Self {
        Self {
            schema_version: Some(EXTENDED_GRAPH_SCHEMA_VERSION),
            max_in_flight,
            ..Self::default()
        }
    }

    /// Append a node and its state (the two lists stay parallel).
    pub fn push(&mut self, spec: GraphNode, state: NodeState) {
        self.graph.nodes.push(spec);
        self.nodes.push(state);
    }

    pub fn node_state_mut(&mut self, id: &str) -> Option<&mut NodeState> {
        self.node_mut(id)
    }

    pub fn spec_of(&self, id: &str) -> Option<&GraphNode> {
        self.spec(id)
    }

    pub fn spec_mut(&mut self, id: &str) -> Option<&mut GraphNode> {
        self.graph.nodes.iter_mut().find(|node| node.id == id)
    }
}

impl GraphNode {
    /// An extended node of `kind` named `label`, depending on `depends_on`.
    /// `role` is the role of a session operation (what the review count
    /// reads), and the kind's name otherwise.
    pub fn extended(
        id: String,
        label: String,
        role: String,
        kind: ExtendedKind,
        depends_on: Vec<String>,
        guard: Option<Guard>,
    ) -> Self {
        Self {
            id,
            role,
            prompt: String::new(),
            depends_on,
            output_schema: None,
            on_failure: OnFailure::Fail,
            max_attempts: None,
            on_exhausted: OnExhausted::Fail,
            requires: Vec::new(),
            tier: None,
            extended: Some(ExtendedNode { kind, label, guard }),
        }
    }
}

impl NodeState {
    /// The initial state of `spec`: a join is `running` from the start (it
    /// is in progress as soon as it exists), anything else `pending`.
    pub fn initial(spec: &GraphNode) -> Self {
        let joins = matches!(
            spec.extended.as_ref().map(|ext| &ext.kind),
            Some(ExtendedKind::Join { .. })
        );
        Self {
            id: spec.id.clone(),
            role: spec.role.clone(),
            status: if joins {
                NodeStatus::Running
            } else {
                NodeStatus::Pending
            },
            depends_on: spec.depends_on.clone(),
            attempts: 0,
            session_id: None,
            result: None,
            reason: None,
            unmet: Vec::new(),
            operation_id: None,
            operation_status: None,
            error: None,
            decision: None,
            cancel_requested: false,
        }
    }
}

/// Indexes of a document's states and specs by id.
struct Index {
    state: HashMap<String, usize>,
    spec: HashMap<String, usize>,
}

impl Index {
    fn of(document: &GraphDocument) -> Self {
        Self {
            state: document
                .nodes
                .iter()
                .enumerate()
                .map(|(i, node)| (node.id.clone(), i))
                .collect(),
            spec: document
                .graph
                .nodes
                .iter()
                .enumerate()
                .map(|(i, node)| (node.id.clone(), i))
                .collect(),
        }
    }

    fn ext<'d>(&self, document: &'d GraphDocument, id: &str) -> Option<&'d ExtendedNode> {
        self.spec
            .get(id)
            .and_then(|i| document.graph.nodes.get(*i))
            .and_then(|spec| spec.extended.as_ref())
    }

    fn status(&self, document: &GraphDocument, id: &str) -> Option<NodeStatus> {
        self.state.get(id).map(|i| document.nodes[*i].status)
    }
}

/// Set an extended node's status: only `succeeded` carries a result.
fn set_status(
    state: &mut NodeState,
    status: NodeStatus,
    error: Option<ContractError>,
    result: Option<Value>,
) {
    state.result = if status == NodeStatus::Succeeded {
        result
    } else {
        None
    };
    state.status = status;
    state.error = error;
}

fn is_operation(ext: &ExtendedNode) -> bool {
    matches!(ext.kind, ExtendedKind::Operation { .. })
}

/// Fold what every admitted extended operation got to into its node.
fn settle_operations(document: &mut GraphDocument, observed: &Observations<'_>) {
    let index = Index::of(document);
    for i in 0..document.nodes.len() {
        let id = document.nodes[i].id.clone();
        if !index.ext(document, &id).is_some_and(is_operation) {
            continue;
        }
        let state = &document.nodes[i];
        let Some(operation_id) = state.operation_id.clone() else {
            continue;
        };
        if state.status.is_terminal() {
            continue;
        }
        let cancel_requested = state.cancel_requested;
        let state = &mut document.nodes[i];
        match observed.operations.get(&operation_id) {
            Some(view) => {
                state.attempts = view.attempts;
                state.session_id = view.session_id.clone();
                state.operation_status = None;
                match view.status {
                    OperationStatus::Pending | OperationStatus::Running => {
                        set_status(state, NodeStatus::Running, None, None)
                    }
                    OperationStatus::Succeeded => {
                        set_status(state, NodeStatus::Succeeded, None, view.result.clone())
                    }
                    OperationStatus::Failed => {
                        set_status(state, NodeStatus::Failed, view.error.clone(), None)
                    }
                    OperationStatus::Cancelled => {
                        set_status(state, NodeStatus::Cancelled, view.error.clone(), None)
                    }
                    OperationStatus::Blocked | OperationStatus::Deferred => {
                        set_status(state, NodeStatus::Blocked, view.error.clone(), None);
                        state.operation_status = Some(view.status);
                    }
                }
            }
            None => {
                let Some(refusal) = observed.refusals.get(&id).cloned() else {
                    continue;
                };
                // The operation API refused to create it. A refusal that
                // depends on what is connected right now blocks the node (and
                // creation is retried every pass); any other is final.
                let retryable = matches!(
                    refusal.error,
                    ContractErrorCode::UnsupportedOperationKind | ContractErrorCode::NotRegistered
                );
                if cancel_requested {
                    set_status(state, NodeStatus::Skipped, Some(refusal), None);
                } else if retryable {
                    set_status(state, NodeStatus::Blocked, Some(refusal), None);
                } else {
                    set_status(state, NodeStatus::Failed, Some(refusal), None);
                }
            }
        }
    }
}

/// How a join stands over its dependencies, if it is decided.
fn evaluate_join(
    document: &GraphDocument,
    index: &Index,
    join: &JoinPolicy,
    depends_on: &[String],
) -> Option<(NodeStatus, Option<ContractError>, Option<Value>)> {
    let mut succeeded: Vec<String> = Vec::new();
    let mut failed: Vec<(String, Option<ContractError>, NodeStatus)> = Vec::new();
    let mut skipped = 0usize;
    let mut open = 0usize;
    for dependency in depends_on {
        let Some(i) = index.state.get(dependency) else {
            open += 1;
            continue;
        };
        let state = &document.nodes[*i];
        let label = index
            .ext(document, dependency)
            .map(|ext| ext.label.clone())
            .unwrap_or_else(|| dependency.clone());
        match state.status {
            NodeStatus::Succeeded => succeeded.push(label),
            NodeStatus::Failed | NodeStatus::Cancelled => {
                failed.push((label, state.error.clone(), state.status))
            }
            NodeStatus::Skipped => skipped += 1,
            _ => open += 1,
        }
    }
    if !depends_on.is_empty() && open == 0 && succeeded.is_empty() && failed.is_empty() {
        // Nothing it joins ran: a branch a condition did not take, or a
        // region that never started. The join did not run either.
        let _ = skipped;
        return Some((NodeStatus::Skipped, None, None));
    }
    let (mode, required, on_failed) = match join {
        JoinPolicy::All { on_failed } => ("all", depends_on.len(), *on_failed),
        JoinPolicy::Any => ("any", 1, FailedBranchPolicy::Exclude),
        JoinPolicy::Quorum { count, on_failed } => ("quorum", *count as usize, *on_failed),
    };
    let first_failure = || {
        failed.first().map(|(label, error, status)| {
            error.clone().unwrap_or_else(|| {
                let word = serde_json::to_value(status)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_default();
                ContractError::new(
                    ContractErrorCode::ExecutionFailed,
                    format!("'{label}' ended {word}"),
                )
            })
        })
    };
    // The join FAILS as soon as its outcome can no longer be a success: a
    // failed dependency under `onFailed: fail`, or too few left to reach the
    // count. It SUCCEEDS once enough succeeded — for `all`, every dependency
    // that ran (with `exclude`, every one that did not fail, and at least
    // one: an excluded failure is never read as success). A skipped
    // dependency never ran, so `all` neither waits for nor counts it.
    let verdict: Option<Result<(), ContractError>> =
        if on_failed == FailedBranchPolicy::Fail && !failed.is_empty() {
            first_failure().map(Err)
        } else if mode == "all" {
            if open > 0 {
                None
            } else if succeeded.is_empty() {
                Some(Err(ContractError::new(
                    ContractErrorCode::ExecutionFailed,
                    "every branch of the join failed; an excluded branch is not a success",
                )))
            } else {
                Some(Ok(()))
            }
        } else if succeeded.len() >= required {
            Some(Ok(()))
        } else if succeeded.len() + open < required {
            Some(Err(first_failure().unwrap_or_else(|| {
                ContractError::new(
                    ContractErrorCode::ExecutionFailed,
                    format!(
                        "the {mode} join needs {required} successful branch(es) and can no longer \
                         reach it"
                    ),
                )
            })))
        } else {
            None
        };
    let verdict = verdict?;
    let decision = json!({
        "join": mode,
        "outcome": if verdict.is_ok() { "succeeded" } else { "failed" },
        "succeeded": succeeded,
        "failed": failed.iter().map(|(label, _, _)| label.clone()).collect::<Vec<_>>(),
    });
    Some(match verdict {
        Ok(()) => (NodeStatus::Succeeded, None, Some(decision)),
        Err(error) => (NodeStatus::Failed, Some(error), Some(decision)),
    })
}

/// Resolve every extended node whose outcome its neighbours now decide, to a
/// fixed point: a node behind a branch its guard's router did not take is
/// skipped; a node (not yet admitted) behind a dependency that ended other
/// than `succeeded` is skipped; a join whose dependencies decide it resolves,
/// and what it no longer needs is cancelled ([`cancel_region`]).
fn resolve_extended(document: &mut GraphDocument) {
    loop {
        let index = Index::of(document);
        let mut changed = false;
        // Nodes before joins: a node behind a failed dependency is skipped
        // for THAT reason before a join resolving over it would cancel it.
        let is_join = |i: &usize| {
            matches!(
                index.ext(document, &document.nodes[*i].id).map(|ext| &ext.kind),
                Some(ExtendedKind::Join { .. })
            )
        };
        let mut order: Vec<usize> = (0..document.nodes.len()).filter(|i| !is_join(i)).collect();
        order.extend((0..document.nodes.len()).filter(|i| is_join(i)));
        for i in order {
            let id = document.nodes[i].id.clone();
            let Some(ext) = index.ext(document, &id).cloned() else {
                continue;
            };
            let state = &document.nodes[i];
            if state.status.is_terminal() {
                continue;
            }
            match &ext.kind {
                ExtendedKind::Join { join, expanding } => {
                    if *expanding {
                        continue;
                    }
                    let depends_on = state.depends_on.clone();
                    let Some((status, error, decision)) =
                        evaluate_join(document, &index, join, &depends_on)
                    else {
                        continue;
                    };
                    let open: Vec<String> = depends_on
                        .iter()
                        .filter(|dep| {
                            index.status(document, dep).is_some_and(|status| !status.is_terminal())
                        })
                        .cloned()
                        .collect();
                    let state = &mut document.nodes[i];
                    state.decision = decision;
                    set_status(state, status, error, None);
                    if !open.is_empty() {
                        let why = if status == NodeStatus::Succeeded {
                            format!("join '{}' was satisfied without it", ext.label)
                        } else {
                            format!("join '{}' failed without it", ext.label)
                        };
                        cancel_region(document, &open, &why);
                    }
                    changed = true;
                }
                ExtendedKind::Operation { .. } if state.operation_id.is_some() => {
                    // Its operation decides it.
                }
                _ => {
                    if let Some(guard) = &ext.guard {
                        if let Some(router) = index.state.get(&guard.router) {
                            let router = &document.nodes[*router];
                            if router.status.is_terminal() {
                                let taken = router.status == NodeStatus::Succeeded
                                    && router
                                        .decision
                                        .as_ref()
                                        .and_then(|decision| decision.get("test"))
                                        .and_then(Value::as_bool)
                                        == Some(guard.branch);
                                if !taken {
                                    set_status(
                                        &mut document.nodes[i],
                                        NodeStatus::Skipped,
                                        None,
                                        None,
                                    );
                                    changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                    let blocker = state.depends_on.iter().find_map(|dep| {
                        let status = index.status(document, dep)?;
                        (status.is_terminal() && status != NodeStatus::Succeeded)
                            .then(|| (dep.clone(), status))
                    });
                    if let Some((dep, status)) = blocker {
                        let label =
                            index.ext(document, &dep).map(|ext| ext.label.clone()).unwrap_or(dep);
                        let word = serde_json::to_value(status)
                            .ok()
                            .and_then(|value| value.as_str().map(str::to_string))
                            .unwrap_or_default();
                        let error = ContractError::new(
                            ContractErrorCode::ExecutionFailed,
                            format!("dependency '{label}' ended {word}, so this never ran"),
                        )
                        .with_node(ext.label.clone());
                        set_status(
                            &mut document.nodes[i],
                            NodeStatus::Skipped,
                            Some(error),
                            None,
                        );
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            return;
        }
    }
}

/// Stop `start` and everything that only feeds it: every node not yet ended
/// whose dependents are ALL being stopped, transitively. A node feeding
/// anything still needed is left alone.
///
/// An extended operation node whose operation may be live is marked
/// `cancel_requested` (the operation is cancelled, or preempted, and the node
/// settles when it reports); one never admitted is skipped; a router is
/// skipped; a join is cancelled.
fn cancel_region(document: &mut GraphDocument, start: &[String], why: &str) {
    let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
    for node in &document.nodes {
        for dep in &node.depends_on {
            dependents.entry(dep.clone()).or_default().push(node.id.clone());
        }
    }
    let index = Index::of(document);
    let mut region: HashSet<String> = start.iter().cloned().collect();
    loop {
        let mut grew = false;
        for node in &document.nodes {
            if region.contains(&node.id) || node.status.is_terminal() {
                continue;
            }
            let Some(mine) = dependents.get(&node.id) else {
                continue;
            };
            if mine.iter().all(|dependent| region.contains(dependent)) {
                region.insert(node.id.clone());
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    stop_nodes(document, &index, &region, why);
}

/// [`cancel_region`] over every node of the document: the owner is stopping
/// (its run failed or was cancelled).
pub fn cancel_all(document: &mut GraphDocument, why: &str) {
    let index = Index::of(document);
    let region: HashSet<String> = document
        .nodes
        .iter()
        .filter(|node| !node.status.is_terminal())
        .map(|node| node.id.clone())
        .collect();
    stop_nodes(document, &index, &region, why);
}

fn stop_nodes(document: &mut GraphDocument, index: &Index, region: &HashSet<String>, why: &str) {
    for i in 0..document.nodes.len() {
        let id = document.nodes[i].id.clone();
        if !region.contains(&id) || document.nodes[i].status.is_terminal() {
            continue;
        }
        let Some(ext) = index.ext(document, &id).cloned() else {
            continue;
        };
        let error = ContractError::new(ContractErrorCode::Cancelled, why.to_string())
            .with_node(ext.label.clone());
        let state = &mut document.nodes[i];
        match ext.kind {
            ExtendedKind::Operation { .. } if state.operation_id.is_some() => {
                state.cancel_requested = true;
            }
            ExtendedKind::Join { .. } => {
                set_status(state, NodeStatus::Cancelled, Some(error), None)
            }
            _ => set_status(state, NodeStatus::Skipped, Some(error), None),
        }
    }
}

/// Block an extended node with `error` (its owner decided it cannot move:
/// an exhausted budget). It stays blocked until its owner decides otherwise.
pub fn block_node(document: &mut GraphDocument, id: &str, error: ContractError) {
    if let Some(state) = document.node_mut(id) {
        if !state.status.is_terminal() {
            set_status(state, NodeStatus::Blocked, Some(error), None);
        }
    }
}

/// Extended operation nodes in flight: admitted and not ended — running,
/// blocked or deferred (each can resume), or being cancelled.
pub fn operations_in_flight(document: &GraphDocument) -> u32 {
    let index = Index::of(document);
    document
        .nodes
        .iter()
        .filter(|node| index.ext(document, &node.id).is_some_and(is_operation))
        .filter(|node| node.operation_id.is_some() && !node.status.is_terminal())
        .count() as u32
}

/// Whether `node`'s dependencies and guard admit it now.
fn ready(document: &GraphDocument, index: &Index, node: &NodeState) -> bool {
    let deps = node
        .depends_on
        .iter()
        .all(|dep| index.status(document, dep) == Some(NodeStatus::Succeeded));
    let guard = index.ext(document, &node.id).and_then(|ext| ext.guard.as_ref());
    let guarded = guard.is_none_or(|guard| {
        index.state.get(&guard.router).is_some_and(|router| {
            let router = &document.nodes[*router];
            router.status == NodeStatus::Succeeded
                && router.decision.as_ref().and_then(|decision| decision.get("test"))
                    == Some(&Value::Bool(guard.branch))
        })
    });
    deps && guarded
}

/// What one extended admission pass did.
struct AdmissionPass {
    admitted: Vec<String>,
    /// A router decided: what it decided may make more nodes ready.
    decided: bool,
}

/// Admit every ready extended node, in document order: a router decides; an
/// operation node is admitted while the in-flight limit allows (further
/// admissions PAUSE at it — the node simply stays pending).
fn admit_extended(document: &mut GraphDocument, binder: &mut dyn NodeBinder) -> AdmissionPass {
    let mut pass = AdmissionPass {
        admitted: Vec::new(),
        decided: false,
    };
    if document.halted.is_some() {
        return pass;
    }
    let mut in_flight = operations_in_flight(document);
    let index = Index::of(document);
    let candidates: Vec<usize> = (0..document.nodes.len())
        .filter(|i| {
            let node = &document.nodes[*i];
            let Some(ext) = index.ext(document, &node.id) else {
                return false;
            };
            let waiting = node.status == NodeStatus::Pending
                || (node.status == NodeStatus::Blocked && node.operation_id.is_none());
            !matches!(ext.kind, ExtendedKind::Join { .. })
                && waiting
                && !node.cancel_requested
                && ready(document, &index, node)
        })
        .collect();
    for i in candidates {
        let id = document.nodes[i].id.clone();
        let Some(spec) = document.spec(&id).cloned() else {
            continue;
        };
        let operation = spec.extended.as_ref().is_some_and(is_operation);
        if operation && document.max_in_flight.is_some_and(|max| in_flight >= max) {
            continue;
        }
        let binding = binder.bind(document, &spec);
        let state = &mut document.nodes[i];
        match binding {
            Binding::Admit { operation_id } => {
                set_status(state, NodeStatus::Running, None, None);
                state.operation_id = Some(operation_id);
                state.operation_status = None;
                in_flight += 1;
                pass.admitted.push(id);
            }
            Binding::Decided(decision) => {
                set_status(state, NodeStatus::Succeeded, None, Some(decision.clone()));
                state.decision = Some(decision);
                pass.decided = true;
            }
            Binding::NotYet => {
                if state.status == NodeStatus::Blocked {
                    set_status(state, NodeStatus::Pending, None, None);
                }
            }
            Binding::Unknown(error) => set_status(state, NodeStatus::Blocked, Some(error), None),
            Binding::Invalid(error) => {
                set_status(state, NodeStatus::Failed, Some(error), None);
                pass.decided = true;
            }
            Binding::Refused(error) => {
                document.halted = Some(error.detail.clone());
                break;
            }
        }
    }
    pass
}

/// The effects a document owes its operations, given what they report.
fn owed_effects(document: &GraphDocument, observed: &Observations<'_>) -> OwedEffects {
    let index = Index::of(document);
    let mut effects = OwedEffects::default();
    for node in &document.nodes {
        if !index.ext(document, &node.id).is_some_and(is_operation) {
            continue;
        }
        let Some(operation_id) = node.operation_id.as_ref() else {
            continue;
        };
        match observed.operations.get(operation_id) {
            Some(view) => {
                // A live operation nothing needs any more is stopped: one
                // being cancelled (until it ends), or one created late — by a
                // replica that stalled past the decision — for a node that
                // already ended otherwise.
                let stray = node.status.is_terminal()
                    && node.status != NodeStatus::Succeeded
                    && !view.status.is_settled();
                let cancelling = node.cancel_requested
                    && !node.status.is_terminal()
                    && !view.status.is_terminal();
                if stray || cancelling {
                    effects.cancel.push(operation_id.clone());
                }
            }
            // Ended without its operation (a final refusal): nothing owed.
            None if node.status.is_terminal() => {}
            None if node.cancel_requested => effects.preempt.push(node.id.clone()),
            None => effects.ensure.push(node.id.clone()),
        }
    }
    effects
}

/// Whether anything in an extended document can still move by itself: an
/// operation is running, or a node is ready to admit (and admission is not
/// halted). A document that cannot is waiting on what blocks it.
pub fn can_progress(document: &GraphDocument) -> bool {
    let index = Index::of(document);
    let in_flight = operations_in_flight(document);
    document.nodes.iter().any(|node| {
        let Some(ext) = index.ext(document, &node.id) else {
            return false;
        };
        match ext.kind {
            ExtendedKind::Join { .. } => false,
            ExtendedKind::Operation { .. } if node.operation_id.is_some() => {
                node.status == NodeStatus::Running
            }
            ExtendedKind::Operation { .. } => {
                document.halted.is_none()
                    && node.status == NodeStatus::Pending
                    && ready(document, &index, node)
                    && document.max_in_flight.is_none_or(|max| in_flight < max)
            }
            ExtendedKind::Router => {
                document.halted.is_none()
                    && node.status == NodeStatus::Pending
                    && ready(document, &index, node)
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Counting reviews
// ---------------------------------------------------------------------------

/// How a set of reviewer nodes reads: the ONE reading of review results,
/// shared by the session graph's gate ([`convergence`]) and a workflow run's
/// `review` completion gate (`crate::workflow_run`), so the two cannot
/// disagree about what counts as clean.
#[derive(Debug, Clone, Default)]
pub struct ReviewCount {
    /// Distinct reviewer nodes that SUCCEEDED and reported no findings.
    pub clean: Vec<String>,
    /// Reviewer nodes that succeeded and reported findings.
    pub dirty: Vec<String>,
    /// Neither: skipped, failed, cancelled, blocked, deferred, or succeeded
    /// without a readable verdict.
    pub uncounted: Vec<UncountedReviewer>,
}

impl ReviewCount {
    /// At least the shared floor of distinct clean reviewers, and none dirty.
    pub fn passes(&self) -> bool {
        meets_reviewer_floor(self.clean.len()) && self.dirty.is_empty()
    }
}

/// Count `reviewers` ([`reviewer_verdict`] each).
pub fn count_reviews<'a>(reviewers: impl IntoIterator<Item = &'a NodeState>) -> ReviewCount {
    let reviewers: Vec<&NodeState> = reviewers.into_iter().collect();
    let verdicts: Vec<(&str, ReviewerVerdict)> = reviewers
        .iter()
        .map(|node| (node.id.as_str(), reviewer_verdict(node)))
        .collect();
    let clean_count = count_clean_reviewers(verdicts.iter().copied());
    let mut clean: Vec<String> = Vec::new();
    for (id, verdict) in &verdicts {
        if verdict.is_clean() && !clean.iter().any(|seen| seen == id) {
            clean.push(id.to_string());
        }
    }
    debug_assert_eq!(clean.len(), clean_count);
    let dirty = verdicts
        .iter()
        .filter(|(_, verdict)| verdict.is_dirty())
        .map(|(id, _)| id.to_string())
        .collect();
    let uncounted = reviewers
        .iter()
        .zip(verdicts.iter())
        .filter(|(_, (_, verdict))| verdict.is_uncounted())
        .map(|(node, _)| UncountedReviewer {
            id: node.id.clone(),
            status: node.status,
            reason: node
                .reason
                .clone()
                .or_else(|| node.error.as_ref().map(|error| error.detail.clone()))
                .or_else(|| {
                    (node.status == NodeStatus::Succeeded)
                        .then(|| "succeeded without a readable verdict".to_string())
                }),
        })
        .collect();
    ReviewCount {
        clean,
        dirty,
        uncounted,
    }
}

// ---------------------------------------------------------------------------
// The convergence gate over a graph
// ---------------------------------------------------------------------------

/// A reviewer node the gate refused to count, and why.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UncountedReviewer {
    pub id: String,
    pub status: NodeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A node that can never become runnable, and what is blocking it.
///
/// The wedge report (M17). "The gate stalls and reports why" used to hold only
/// while the excluded nodes were LEAVES: a graph with no runnable node and
/// nodes still `pending` reported `converged=false stalled=false` forever,
/// which reads to a Manager as "still working".
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedNode {
    pub id: String,
    /// The dependency that will never succeed.
    pub blocked_by: String,
    /// That dependency's status — the reason it will never succeed.
    pub blocker_status: NodeStatus,
}

/// What `GET /graph` reports about the round the graph represents.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphConvergence {
    /// Distinct reviewer nodes that SUCCEEDED and reported no findings.
    pub clean_reviewers: usize,
    /// Reviewer nodes that succeeded and reported findings.
    pub dirty_reviewers: usize,
    /// Reviewer nodes that are neither — the safety property in list form.
    pub uncounted_reviewers: Vec<UncountedReviewer>,
    pub required_clean_reviewers: usize,
    pub converged: bool,
    /// Nothing left to run, and not converged. The campaign is stuck and the
    /// Manager is being told so rather than being handed a clean round.
    ///
    /// Three ways to be stuck, and the third is M17's: every node is terminal;
    /// admission has halted; or the graph is WEDGED — no node can run and not
    /// every node is terminal.
    pub stalled: bool,
    /// Non-terminal nodes that can never become runnable, each naming its
    /// blocker. Empty on a healthy graph.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked_nodes: Vec<BlockedNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Nodes that will never run, each named with what blocks it.
///
/// A node is blocked when a dependency has reached a terminal status that is
/// not `succeeded` — or, transitively, when a dependency is itself blocked.
/// `admit_ready_nodes` requires every dependency `succeeded`, so those are
/// exactly the nodes admission can never reach.
fn blocked_nodes(document: &GraphDocument) -> Vec<BlockedNode> {
    let mut blocked: Vec<BlockedNode> = Vec::new();
    // Fixed point rather than one pass: a chain a -> b -> c is only fully
    // reported once `b`'s own blockage is known.
    loop {
        let known: HashSet<&str> = blocked.iter().map(|entry| entry.id.as_str()).collect();
        let mut found = None;
        for node in &document.nodes {
            if node.status.is_terminal() || known.contains(node.id.as_str()) {
                continue;
            }
            for dependency in &node.depends_on {
                let Some(dep) = document.node(dependency) else {
                    continue;
                };
                let dep_blocked = known.contains(dep.id.as_str());
                if (dep.status.is_terminal() && dep.status != NodeStatus::Succeeded) || dep_blocked
                {
                    found = Some(BlockedNode {
                        id: node.id.clone(),
                        blocked_by: dep.id.clone(),
                        blocker_status: dep.status,
                    });
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        match found {
            Some(entry) => blocked.push(entry),
            None => break,
        }
    }
    blocked
}

/// Read one reviewer node's contribution.
///
/// The three-way split is M15's, applied to a node instead of a ledger round: a
/// verdict that cannot be READ is a third outcome beside clean and dirty. A
/// `succeeded` reviewer that recorded no result has certified nothing.
pub fn reviewer_verdict(node: &NodeState) -> ReviewerVerdict {
    verdict_of_result(node.status == NodeStatus::Succeeded, node.result.as_ref())
}

/// The verdict a reviewer's validated result reports — the ONE reading of a
/// review result, shared by the session task graph's gate ([`convergence`])
/// and a workflow run's `review` completion gate
/// (`crate::workflow_run`), so the two cannot disagree about what counts as
/// clean. A reviewer that did not succeed, or succeeded without a readable
/// verdict, is [`ReviewerVerdict::Uncounted`].
pub fn verdict_of_result(succeeded: bool, result: Option<&Value>) -> ReviewerVerdict {
    if !succeeded {
        return ReviewerVerdict::Uncounted;
    }
    let Some(result) = result.and_then(Value::as_object) else {
        return ReviewerVerdict::Uncounted;
    };
    if let Some(findings) = result.get("findings").and_then(Value::as_array) {
        return if findings.is_empty() {
            ReviewerVerdict::Clean
        } else {
            ReviewerVerdict::Dirty
        };
    }
    match result.get("verdict").and_then(Value::as_str) {
        Some("clean") => ReviewerVerdict::Clean,
        Some(_) => ReviewerVerdict::Dirty,
        None => ReviewerVerdict::Uncounted,
    }
}

/// The gate. **Counts `succeeded` reviewer nodes only.**
///
/// `skipped`, `failed` and `deferred` reviewers are neither clean nor dirty:
/// they do not contribute to the ≥2-distinct-reviewers requirement and they do
/// not satisfy it. Without that, `onFailure: "skip"` is a route to
/// manufacturing convergence — a campaign whose reviewers keep timing out
/// skips its way to two "clean" rounds and declares the work done. With it,
/// skipping can only ever FAIL TO ADVANCE the gate.
pub fn convergence(document: &GraphDocument) -> GraphConvergence {
    let count = count_reviews(document.nodes.iter().filter(|node| node.role == "reviewer"));
    let converged = count.passes();
    let clean = count.clean.len();
    let dirty = count.dirty.len();
    let uncounted = count.uncounted;

    let outstanding = document.nodes.iter().any(|node| !node.status.is_terminal());
    // Runnable: something is in flight, or something `pending` has every
    // dependency `succeeded` and could therefore be admitted on the next pass.
    let runnable = document.nodes.iter().any(|node| {
        node.status == NodeStatus::Running
            || (node.status == NodeStatus::Pending
                && node.depends_on.iter().all(|dependency| {
                    document.node(dependency).is_some_and(|dep| dep.status == NodeStatus::Succeeded)
                }))
    });
    let blocked = blocked_nodes(document);
    // WEDGED: work outstanding, nothing able to run, and admission not halted.
    // A halted graph is already reported as halted, and calling that a wedge
    // would replace a precise reason with a vaguer one.
    let wedged = outstanding && !runnable && document.halted.is_none();
    let stalled = !converged && (!outstanding || document.halted.is_some() || wedged);

    let reason = if converged {
        None
    } else if let Some(halted) = document.halted.clone() {
        Some(format!("the graph is not admitting new work: {halted}"))
    } else if wedged {
        Some(format!(
            "the graph is wedged: no node can run and not every node is terminal. {}",
            if blocked.is_empty() {
                "No node names a blocking dependency, so the plan itself is unreachable".to_string()
            } else {
                format!(
                    "Blocked: {}",
                    blocked
                        .iter()
                        .map(|entry| format!(
                            "'{}' waits on '{}' ({})",
                            entry.id,
                            entry.blocked_by,
                            serde_json::to_value(entry.blocker_status)
                                .ok()
                                .and_then(|value| value.as_str().map(str::to_string))
                                .unwrap_or_default()
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        ))
    } else if dirty > 0 {
        Some(format!(
            "{dirty} reviewer(s) reported findings; the round is not clean"
        ))
    } else if !uncounted.is_empty() {
        Some(format!(
            "only {clean} of the {MIN_CLEAN_INDEPENDENT_REVIEWERS} required clean reviewers \
             reported; {} reviewer node(s) are uncounted ({}). A skipped, failed or deferred \
             reviewer is neither a clean review nor a dirty one",
            uncounted.len(),
            uncounted
                .iter()
                .map(|entry| format!(
                    "{}={}",
                    entry.id,
                    serde_json::to_value(entry.status)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_string))
                        .unwrap_or_default()
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    } else {
        Some(format!(
            "only {clean} of the {MIN_CLEAN_INDEPENDENT_REVIEWERS} required clean reviewers have \
             reported"
        ))
    };

    GraphConvergence {
        clean_reviewers: clean,
        dirty_reviewers: dirty,
        uncounted_reviewers: uncounted,
        required_clean_reviewers: MIN_CLEAN_INDEPENDENT_REVIEWERS,
        converged,
        stalled,
        blocked_nodes: blocked,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str, role: &str, deps: &[&str]) -> GraphNode {
        GraphNode {
            id: id.to_string(),
            role: role.to_string(),
            prompt: format!("do {id}"),
            depends_on: deps.iter().map(|dep| dep.to_string()).collect(),
            output_schema: None,
            on_failure: OnFailure::Fail,
            max_attempts: None,
            on_exhausted: OnExhausted::Fail,
            requires: Vec::new(),
            tier: None,
            extended: None,
        }
    }

    fn graph(nodes: Vec<GraphNode>) -> TaskGraph {
        TaskGraph {
            nodes,
            schemas: Map::new(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_default_on_failure_is_fail() {
        // Load-bearing: a node that acts on the world (pushes a commit, opens a
        // PR) must not be retried, because the retry does not undo the effect.
        assert_eq!(OnFailure::default(), OnFailure::Fail);
        let parsed: GraphNode = serde_json::from_value(json!({
            "id": "push", "role": "implementation", "prompt": "push the branch"
        }))
        .expect("node parses");
        assert_eq!(parsed.on_failure, OnFailure::Fail);
        assert_eq!(parsed.attempt_budget(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_cycle_is_named_not_merely_detected() {
        let err = validate(&graph(vec![
            node("a", "implementation", &["c"]),
            node("b", "implementation", &["a"]),
            node("c", "implementation", &["b"]),
        ]))
        .expect_err("a cycle must be refused");
        let rejection = err.into_rejection();
        assert_eq!(rejection.error, "graph_cycle");
        let cycle = rejection.cycle.expect("the cycle must be named");
        for id in ["a", "b", "c"] {
            assert!(
                cycle.contains(&id.to_string()),
                "cycle {cycle:?} omits {id}"
            );
        }
        assert_eq!(
            cycle.first(),
            cycle.last(),
            "a named cycle must close back on itself: {cycle:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_self_edge_is_a_cycle() {
        let err = validate(&graph(vec![node("a", "implementation", &["a"])]))
            .expect_err("a self-edge is a cycle");
        assert_eq!(err.into_rejection().error, "graph_cycle");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_node_may_not_name_its_agent() {
        let err = parse_and_validate(&json!({
            "nodes": [{
                "id": "impl", "role": "implementation", "prompt": "go",
                "agent": "codex"
            }]
        }))
        .expect_err("a node naming an agent must be refused");
        let rejection = err.into_rejection();
        assert_eq!(rejection.error, "graph_node_names_infrastructure");
        assert!(rejection.detail.contains("agent"), "{}", rejection.detail);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_template_may_only_read_its_own_dependencies() {
        let mut reviewer = node("review", "reviewer", &[]);
        reviewer.prompt = "Review {{ inputs.impl.summary }}".to_string();
        let err = validate(&graph(vec![node("impl", "implementation", &[]), reviewer]))
            .expect_err("an unbound input must be refused");
        assert_eq!(err.into_rejection().error, "graph_unknown_input");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn depth_is_bounded() {
        let mut nodes = vec![node("n0", "implementation", &[])];
        for index in 1..=MAX_GRAPH_DEPTH {
            let previous = format!("n{}", index - 1);
            nodes.push(node(
                &format!("n{index}"),
                "implementation",
                &[previous.as_str()],
            ));
        }
        let err = validate(&graph(nodes)).expect_err("an over-deep chain must be refused");
        assert_eq!(err.into_rejection().error, "graph_too_deep");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_absent_result_is_an_error_not_an_empty_string() {
        let mut reviewer = node("review", "reviewer", &["impl"]);
        reviewer.prompt = "Review {{ inputs.impl.summary }} carefully".to_string();
        let err = render_prompt(&reviewer, &HashMap::new())
            .expect_err("a missing dependency result must not render as an empty string");
        assert_eq!(
            err,
            TemplateError::AbsentResult {
                dependency: "impl".to_string()
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_present_result_interpolates_by_path() {
        let mut reviewer = node("review", "reviewer", &["impl"]);
        reviewer.prompt = "Review {{ inputs.impl.summary }} / {{inputs.impl.count}}".to_string();
        let mut results = HashMap::new();
        results.insert(
            "impl".to_string(),
            json!({ "summary": "rotated the token", "count": 3 }),
        );
        assert_eq!(
            render_prompt(&reviewer, &results).expect("renders"),
            "Review rotated the token / 3"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn skip_propagates_transitively() {
        let mut document = GraphDocument::initial(graph(vec![
            node("a", "implementation", &[]),
            node("b", "implementation", &["a"]),
            node("c", "reviewer", &["b"]),
        ]));
        // `a` skips; `b` and `c` must follow even though neither names `a`.
        document.graph.nodes[0].on_failure = OnFailure::Skip;
        document.nodes[0].status = NodeStatus::Running;
        document.nodes[0].session_id = Some("s-a".to_string());
        let mut observed = HashMap::new();
        observed.insert(
            "s-a".to_string(),
            ObservedSession {
                status: SessionStatus::Failed,
                result: None,
            },
        );
        let admissions = reconcile(&mut document, &observed);
        assert!(admissions.is_empty(), "{admissions:?}");
        for id in ["a", "b", "c"] {
            assert_eq!(
                document.node(id).expect(id).status,
                NodeStatus::Skipped,
                "{id} should have been skipped"
            );
            assert!(document.node(id).expect(id).result.is_none());
        }
        assert!(document.halted.is_none(), "a skip does not halt the graph");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_skipped_node_serializes_without_a_result_key() {
        let state = NodeState {
            id: "review".to_string(),
            role: "reviewer".to_string(),
            status: NodeStatus::Skipped,
            depends_on: Vec::new(),
            attempts: 1,
            session_id: None,
            result: None,
            reason: Some("skipped".to_string()),
            unmet: Vec::new(),
            operation_id: None,
            operation_status: None,
            error: None,
            decision: None,
            cancel_requested: false,
        };
        let value = serde_json::to_value(&state).expect("serializes");
        assert!(
            !value.as_object().expect("object").contains_key("result"),
            "a skipped node's result must be ABSENT, not null: {value}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_failing_node_halts_admission_by_default() {
        let mut document = GraphDocument::initial(graph(vec![
            node("a", "implementation", &[]),
            node("b", "implementation", &[]),
        ]));
        document.nodes[0].status = NodeStatus::Running;
        document.nodes[0].session_id = Some("s-a".to_string());
        let mut observed = HashMap::new();
        observed.insert(
            "s-a".to_string(),
            ObservedSession {
                status: SessionStatus::Failed,
                result: None,
            },
        );
        let admissions = reconcile(&mut document, &observed);
        assert!(
            admissions.is_empty(),
            "a halted graph admits nothing new: {admissions:?}"
        );
        assert_eq!(document.node("a").expect("a").status, NodeStatus::Failed);
        assert_eq!(document.node("b").expect("b").status, NodeStatus::Pending);
        assert!(document.halted.is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn retry_re_admits_until_the_budget_is_spent() {
        let mut spec = node("flaky", "reviewer", &[]);
        spec.on_failure = OnFailure::Retry;
        spec.max_attempts = Some(2);
        spec.on_exhausted = OnExhausted::Skip;
        let mut document = GraphDocument::initial(graph(vec![spec]));

        for attempt in 1..=2 {
            let admissions = reconcile(&mut document, &HashMap::new());
            assert_eq!(admissions.len(), 1, "attempt {attempt} should be admitted");
            mark_started(&mut document, "flaky", &format!("s-{attempt}"));
            let mut observed = HashMap::new();
            observed.insert(
                format!("s-{attempt}"),
                ObservedSession {
                    status: SessionStatus::Failed,
                    result: None,
                },
            );
            reconcile(&mut document, &observed);
        }
        assert_eq!(
            document.node("flaky").expect("flaky").status,
            NodeStatus::Skipped,
            "an exhausted retry budget applies onExhausted"
        );
        assert_eq!(document.node("flaky").expect("flaky").attempts, 2);
    }

    /// The milestone's load-bearing assertion, at the level of the gate itself.
    #[test]
    #[serial_test::parallel(env)]
    fn skipped_reviewers_cannot_manufacture_convergence() {
        let mut document = GraphDocument::initial(graph(vec![
            node("impl", "implementation", &[]),
            node("review-correctness", "reviewer", &["impl"]),
            node("review-security", "reviewer", &["impl"]),
        ]));
        document.nodes[0].status = NodeStatus::Succeeded;
        for index in 1..=2 {
            document.nodes[index].status = NodeStatus::Skipped;
            document.nodes[index].reason = Some("reviewer errored; onFailure is skip".to_string());
        }
        let gate = convergence(&document);
        assert_eq!(gate.clean_reviewers, 0);
        assert!(!gate.converged);
        assert!(gate.stalled, "nothing is left to run and it is not clean");
        assert_eq!(gate.uncounted_reviewers.len(), 2);
        assert!(gate.reason.is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn failed_and_deferred_reviewers_are_excluded_too() {
        for status in [NodeStatus::Failed, NodeStatus::Deferred] {
            let mut document = GraphDocument::initial(graph(vec![
                node("review-a", "reviewer", &[]),
                node("review-b", "reviewer", &[]),
            ]));
            document.nodes[0].status = status;
            document.nodes[1].status = NodeStatus::Succeeded;
            document.nodes[1].result = Some(json!({ "findings": [] }));
            let gate = convergence(&document);
            assert_eq!(
                gate.clean_reviewers, 1,
                "a {status:?} reviewer must not be counted clean"
            );
            assert!(!gate.converged, "one clean reviewer is below the floor");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_succeeded_reviewer_without_a_readable_verdict_is_uncounted() {
        let mut document = GraphDocument::initial(graph(vec![node("review-a", "reviewer", &[])]));
        document.nodes[0].status = NodeStatus::Succeeded;
        document.nodes[0].result = Some(json!("looks fine to me"));
        let gate = convergence(&document);
        assert_eq!(gate.clean_reviewers, 0);
        assert_eq!(gate.uncounted_reviewers.len(), 1);
    }

    /// M21: the floor this gate ENFORCES is the floor the shared module DEFINES.
    ///
    /// Probed behaviourally rather than compared against the constant it already
    /// mentions: a gate holding its own literal `2` would pass a constant
    /// comparison, because the constant is 2. This measures the smallest number
    /// of clean reviewer nodes the gate actually accepts, so raising the shared
    /// floor fails here until this gate moves with it.
    ///
    /// Its two siblings do the same on their own sides:
    /// `ah-cli::spec::the_native_gate_enforces_the_shared_reviewer_floor` and
    /// `packages/workflow-sdk/tests/ledger.test.ts`, which reads the floor from
    /// the GENERATED view of this same module.
    #[test]
    #[serial_test::parallel(env)]
    fn the_graph_gate_enforces_the_shared_reviewer_floor() {
        let accepts = |clean: usize| {
            let nodes: Vec<GraphNode> = (0..clean)
                .map(|index| node(&format!("review-{index}"), "reviewer", &[]))
                .collect();
            let mut document = GraphDocument::initial(graph(nodes));
            for state in &mut document.nodes {
                state.status = NodeStatus::Succeeded;
                state.result = Some(json!({ "findings": [] }));
            }
            convergence(&document).converged
        };
        // A graph with no reviewers at all is a degenerate case the gate must
        // never call converged — otherwise "delete the reviewers" is a route to
        // convergence.
        assert!(
            !accepts(0),
            "a graph with no reviewers has certified nothing"
        );
        let measured_floor = (1..8)
            .find(|clean| accepts(*clean))
            .expect("some reviewer count clears the gate; otherwise nothing ever converges");
        assert_eq!(
            measured_floor, MIN_CLEAN_INDEPENDENT_REVIEWERS,
            "the graph gate's reviewer floor must BE the shared one, not a local \
             literal that happens to match it today"
        );
    }

    /// M17, inherited from M16's verification: `deferred` must reach dependents.
    ///
    /// The reproduction M16 recorded, verbatim: `impl` succeeded, `review-a`
    /// deferred, `decide` depends on `review-a`. Before the fix nothing was
    /// admitted, `decide` stayed `pending` forever, and the gate reported
    /// `converged=false stalled=false` — permanently, which reads to a Manager
    /// as "still working".
    #[test]
    #[serial_test::parallel(env)]
    fn a_deferred_node_reaches_its_dependents() {
        let mut document = GraphDocument::initial(graph(vec![
            node("impl", "implementation", &[]),
            node("review-a", "reviewer", &["impl"]),
            node("decide", "supervisor", &["review-a"]),
        ]));
        document.nodes[0].status = NodeStatus::Succeeded;
        document.nodes[0].result = Some(json!({ "summary": "done" }));
        mark_deferred(
            &mut document,
            "review-a",
            "task budget exhausted: 0 remaining",
        );

        let admissions = reconcile(&mut document, &HashMap::new());
        assert!(
            admissions.is_empty(),
            "nothing can be admitted behind an unfunded node: {admissions:?}"
        );
        assert_eq!(
            document.node("decide").expect("decide").status,
            NodeStatus::Deferred,
            "a dependent of a deferred node must not sit pending forever"
        );
        assert!(
            document
                .node("decide")
                .expect("decide")
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("review-a"),
            "the dependent's reason must name what blocked it: {:?}",
            document.node("decide").expect("decide").reason
        );
        // The dependent inherits DEFERRED, not `skipped`: "we ran out of money"
        // is retryable when the user raises the ceiling; "that work is not
        // happening" is not, and a Manager has to be able to tell them apart.
        assert_ne!(
            document.node("decide").expect("decide").status,
            NodeStatus::Skipped
        );
        let gate = convergence(&document);
        assert!(!gate.converged);
        assert!(
            gate.stalled,
            "the gate must stall rather than report a live campaign: {gate:?}"
        );
    }

    /// M17: a WEDGED graph reports itself wedged and names the blocker.
    ///
    /// Constructed directly rather than through `reconcile`, because
    /// [`propagate_exclusions`] is what keeps a wedge from arising through the
    /// scheduler today. This is the invariant behind that: whenever no node can
    /// run and not every node is terminal, the gate says so and names the
    /// blocking node — so a future terminal status that nobody remembers to
    /// propagate degrades to a reported stall rather than to silence.
    #[test]
    #[serial_test::parallel(env)]
    fn a_wedged_graph_reports_itself_wedged_and_names_the_blocker() {
        let mut document = GraphDocument::initial(graph(vec![
            node("impl", "implementation", &[]),
            node("review-a", "reviewer", &["impl"]),
            node("decide", "supervisor", &["review-a"]),
        ]));
        document.nodes[0].status = NodeStatus::Succeeded;
        document.nodes[1].status = NodeStatus::Deferred;
        document.nodes[1].reason = Some("task budget exhausted".to_string());
        // `decide` is left PENDING: the wedge this reports is exactly the state
        // M16 could reach and could not describe.
        assert_eq!(
            document.node("decide").expect("decide").status,
            NodeStatus::Pending
        );

        let gate = convergence(&document);
        assert!(gate.stalled, "a wedged graph is stalled: {gate:?}");
        assert!(!gate.converged);
        let blocked = &gate.blocked_nodes;
        assert_eq!(blocked.len(), 1, "{blocked:?}");
        assert_eq!(blocked[0].id, "decide");
        assert_eq!(blocked[0].blocked_by, "review-a");
        assert_eq!(blocked[0].blocker_status, NodeStatus::Deferred);
        let reason = gate.reason.clone().expect("a wedge must report why");
        assert!(reason.contains("wedged"), "{reason}");
        assert!(
            reason.contains("decide") && reason.contains("review-a"),
            "the reason must NAME the blocking node: {reason}"
        );
    }

    /// The control for the wedge report: a graph that is merely still working
    /// must not be called wedged.
    #[test]
    #[serial_test::parallel(env)]
    fn a_graph_with_work_left_to_do_is_not_wedged() {
        let mut document = GraphDocument::initial(graph(vec![
            node("impl", "implementation", &[]),
            node("review-a", "reviewer", &["impl"]),
        ]));
        document.nodes[0].status = NodeStatus::Running;
        let gate = convergence(&document);
        assert!(!gate.stalled, "a running node is not a wedge: {gate:?}");
        assert!(gate.blocked_nodes.is_empty(), "{:?}", gate.blocked_nodes);

        // And a pending node whose dependency has succeeded is admissible, so
        // still not a wedge.
        document.nodes[0].status = NodeStatus::Succeeded;
        let gate = convergence(&document);
        assert!(!gate.stalled, "{gate:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn two_clean_reviewers_do_converge() {
        // The control: without this the gate could pass merely by never
        // converging, which is not a gate.
        let mut document = GraphDocument::initial(graph(vec![
            node("review-a", "reviewer", &[]),
            node("review-b", "reviewer", &[]),
        ]));
        for index in 0..2 {
            document.nodes[index].status = NodeStatus::Succeeded;
            document.nodes[index].result = Some(json!({ "findings": [] }));
        }
        let gate = convergence(&document);
        assert_eq!(gate.clean_reviewers, 2);
        assert!(gate.converged);
        assert!(!gate.stalled);
    }

    // -- the versioned node union (graph schema version 2) -------------------

    /// A binder that admits every operation node as operation `op-<id>` and
    /// decides routers from a fixed table — the run layer's job, reduced to
    /// what these scheduler tests need.
    #[derive(Default)]
    struct TableBinder {
        decisions: HashMap<String, Binding>,
        bound: Vec<String>,
    }

    impl NodeBinder for TableBinder {
        fn bind(&mut self, _document: &GraphDocument, node: &GraphNode) -> Binding {
            self.bound.push(node.id.clone());
            match self.decisions.get(&node.id) {
                Some(binding) => binding.clone(),
                None => Binding::Admit {
                    operation_id: format!("op-{}", node.id),
                },
            }
        }
    }

    fn op(id: &str, deps: &[&str]) -> GraphNode {
        GraphNode::extended(
            id.into(),
            id.into(),
            "wait".into(),
            ExtendedKind::Operation {
                operation: OperationKind::Wait,
            },
            deps.iter().map(|dep| dep.to_string()).collect(),
            None,
        )
    }

    fn join(id: &str, policy: JoinPolicy, deps: &[&str]) -> GraphNode {
        GraphNode::extended(
            id.into(),
            id.into(),
            "parallel".into(),
            ExtendedKind::Join {
                join: policy,
                expanding: false,
            },
            deps.iter().map(|dep| dep.to_string()).collect(),
            None,
        )
    }

    fn extended_document(max_in_flight: Option<u32>, nodes: Vec<GraphNode>) -> GraphDocument {
        let mut document = GraphDocument::extended(max_in_flight);
        for node in nodes {
            let state = NodeState::initial(&node);
            document.push(node, state);
        }
        document
    }

    fn observed(status: OperationStatus, result: Option<Value>) -> ObservedOperation {
        ObservedOperation {
            status,
            result,
            error: (status != OperationStatus::Succeeded && status != OperationStatus::Running)
                .then(|| ContractError::new(ContractErrorCode::ExecutionFailed, "it ended")),
            attempts: 1,
            session_id: None,
        }
    }

    fn pass(
        document: &mut GraphDocument,
        binder: &mut TableBinder,
        operations: &HashMap<String, ObservedOperation>,
    ) -> Reconciliation {
        let sessions = HashMap::new();
        let refusals = HashMap::new();
        reconcile_with(
            document,
            &Observations {
                sessions: &sessions,
                operations,
                refusals: &refusals,
            },
            binder,
        )
    }

    fn status_of(document: &GraphDocument, id: &str) -> NodeStatus {
        document.node(id).unwrap().status
    }

    #[test]
    #[serial_test::parallel(env)]
    fn put_graph_refuses_extended_nodes_and_a_legacy_graph_keeps_its_shape() {
        let err = parse_and_validate(&json!({"nodes": [{
            "id": "x", "role": "implementation", "prompt": "go",
            "extended": {"kind": "router", "label": "x"}
        }]}))
        .expect_err("putGraph schedules session nodes only");
        assert_eq!(err.into_rejection().error, "graph_unsupported_node_kind");
        // A legacy document serializes exactly as it did before the union.
        let document = GraphDocument::initial(graph(vec![node("impl", "implementation", &[])]));
        let text = serde_json::to_string(&document).unwrap();
        for absent in [
            "schemaVersion",
            "extended",
            "operationId",
            "maxInFlight",
            "cancelRequested",
        ] {
            assert!(!text.contains(absent), "{absent} in {text}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_scheduler_admits_operations_in_dependency_order_and_records_their_ids() {
        let mut document = extended_document(
            None,
            vec![
                op("a", &[]),
                op("b", &["a"]),
                join(
                    "seq",
                    JoinPolicy::All {
                        on_failed: FailedBranchPolicy::Fail,
                    },
                    &["a", "b"],
                ),
            ],
        );
        let mut binder = TableBinder::default();
        let mut operations = HashMap::new();
        let first = pass(&mut document, &mut binder, &operations);
        assert_eq!(first.admitted, vec!["a".to_string()]);
        assert_eq!(
            document.node("a").unwrap().operation_id.as_deref(),
            Some("op-a")
        );
        // The operation does not exist yet: the document owes its creation.
        assert_eq!(first.effects.ensure, vec!["a".to_string()]);
        assert_eq!(status_of(&document, "b"), NodeStatus::Pending);
        assert_eq!(status_of(&document, "seq"), NodeStatus::Running);
        operations.insert(
            "op-a".to_string(),
            observed(OperationStatus::Succeeded, Some(json!(1))),
        );
        let second = pass(&mut document, &mut binder, &operations);
        assert_eq!(second.admitted, vec!["b".to_string()]);
        assert_eq!(document.node("a").unwrap().result, Some(json!(1)));
        operations.insert(
            "op-b".to_string(),
            observed(OperationStatus::Succeeded, None),
        );
        pass(&mut document, &mut binder, &operations);
        assert_eq!(status_of(&document, "seq"), NodeStatus::Succeeded);
        assert_eq!(binder.bound, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_resolved_join_cancels_only_what_feeds_nothing_else() {
        // `any` over two branches; `shared` feeds both the slow branch and a
        // node outside the join, so it is not the join's to cancel.
        let mut document = extended_document(
            None,
            vec![
                op("shared", &[]),
                op("fast", &[]),
                op("slow", &["shared"]),
                join("race", JoinPolicy::Any, &["fast", "slow"]),
                op("after", &["shared"]),
            ],
        );
        let mut binder = TableBinder::default();
        let mut operations = HashMap::new();
        pass(&mut document, &mut binder, &operations);
        operations.insert("op-shared".into(), observed(OperationStatus::Running, None));
        operations.insert("op-fast".into(), observed(OperationStatus::Succeeded, None));
        let reconciled = pass(&mut document, &mut binder, &operations);
        assert_eq!(status_of(&document, "race"), NodeStatus::Succeeded);
        // `slow` never started: skipped. `shared` still runs: `after` needs it.
        assert_eq!(status_of(&document, "slow"), NodeStatus::Skipped);
        assert!(!document.node("shared").unwrap().cancel_requested);
        assert!(reconciled.effects.cancel.is_empty());
        assert_eq!(
            document.node("race").unwrap().decision.as_ref().unwrap()["succeeded"],
            json!(["fast"])
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cancelling_a_live_operation_is_owed_until_it_reports_and_an_unseen_one_is_preempted() {
        let mut document = extended_document(
            None,
            vec![
                op("a", &[]),
                op("b", &[]),
                join(
                    "all",
                    JoinPolicy::All {
                        on_failed: FailedBranchPolicy::Fail,
                    },
                    &["a", "b"],
                ),
            ],
        );
        let mut binder = TableBinder::default();
        let mut operations = HashMap::new();
        pass(&mut document, &mut binder, &operations);
        // `a` exists and runs; `b` was admitted but never created.
        operations.insert("op-a".into(), observed(OperationStatus::Running, None));
        cancel_all(&mut document, "the run was cancelled");
        let reconciled = pass(&mut document, &mut binder, &operations);
        assert_eq!(reconciled.effects.cancel, vec!["op-a".to_string()]);
        assert_eq!(reconciled.effects.preempt, vec!["b".to_string()]);
        assert_eq!(status_of(&document, "all"), NodeStatus::Cancelled);
        assert_eq!(operations_in_flight(&document), 2, "both can still act");
        operations.insert("op-a".into(), observed(OperationStatus::Cancelled, None));
        operations.insert("op-b".into(), observed(OperationStatus::Cancelled, None));
        let reconciled = pass(&mut document, &mut binder, &operations);
        assert_eq!(reconciled.effects, OwedEffects::default());
        assert_eq!(status_of(&document, "a"), NodeStatus::Cancelled);
        assert_eq!(operations_in_flight(&document), 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_router_guard_skips_the_branch_not_taken_and_an_unknown_decision_blocks() {
        let guarded = |id: &str, branch: bool| {
            GraphNode::extended(
                id.into(),
                id.into(),
                "wait".into(),
                ExtendedKind::Operation {
                    operation: OperationKind::Wait,
                },
                vec!["test".into()],
                Some(Guard {
                    router: "test".into(),
                    branch,
                }),
            )
        };
        let router = GraphNode::extended(
            "test".into(),
            "cond".into(),
            "router".into(),
            ExtendedKind::Router,
            Vec::new(),
            None,
        );
        let nodes = || {
            vec![
                router.clone(),
                guarded("yes", true),
                guarded("no", false),
                join(
                    "cond",
                    JoinPolicy::All {
                        on_failed: FailedBranchPolicy::Fail,
                    },
                    &["test", "yes", "no"],
                ),
            ]
        };
        let mut document = extended_document(None, nodes());
        let mut binder = TableBinder::default();
        binder.decisions.insert("test".into(), Binding::Decided(json!({"test": false})));
        let operations = HashMap::new();
        let reconciled = pass(&mut document, &mut binder, &operations);
        assert_eq!(reconciled.admitted, vec!["no".to_string()]);
        assert_eq!(status_of(&document, "yes"), NodeStatus::Skipped);
        assert!(!binder.bound.contains(&"yes".to_string()), "never bound");

        let mut document = extended_document(None, nodes());
        let mut binder = TableBinder::default();
        binder.decisions.insert(
            "test".into(),
            Binding::Unknown(ContractError::new(
                ContractErrorCode::ConditionUnknown,
                "nothing to read",
            )),
        );
        let reconciled = pass(&mut document, &mut binder, &operations);
        assert!(reconciled.admitted.is_empty());
        assert_eq!(status_of(&document, "test"), NodeStatus::Blocked);
        assert_eq!(status_of(&document, "yes"), NodeStatus::Pending);
        assert_eq!(status_of(&document, "no"), NodeStatus::Pending);
        assert!(
            !can_progress(&document),
            "an unknown router waits for nothing"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn blocked_and_deferred_operations_hold_their_in_flight_slots() {
        let mut document =
            extended_document(Some(2), vec![op("a", &[]), op("b", &[]), op("c", &[])]);
        let mut binder = TableBinder::default();
        let mut operations = HashMap::new();
        let reconciled = pass(&mut document, &mut binder, &operations);
        assert_eq!(reconciled.admitted, vec!["a".to_string(), "b".to_string()]);
        operations.insert("op-a".into(), observed(OperationStatus::Blocked, None));
        operations.insert("op-b".into(), observed(OperationStatus::Deferred, None));
        let reconciled = pass(&mut document, &mut binder, &operations);
        assert!(
            reconciled.admitted.is_empty(),
            "both can resume: no slot is free"
        );
        assert_eq!(status_of(&document, "a"), NodeStatus::Blocked);
        assert_eq!(
            document.node("b").unwrap().operation_status,
            Some(OperationStatus::Deferred)
        );
        assert_eq!(operations_in_flight(&document), 2);
        operations.insert("op-a".into(), observed(OperationStatus::Failed, None));
        let reconciled = pass(&mut document, &mut binder, &operations);
        assert_eq!(reconciled.admitted, vec!["c".to_string()]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_failure_skips_dependents_and_only_joins_decide_what_it_means() {
        let mut document = extended_document(
            None,
            vec![
                op("a", &[]),
                op("b", &["a"]),
                join(
                    "left",
                    JoinPolicy::All {
                        on_failed: FailedBranchPolicy::Fail,
                    },
                    &["a", "b"],
                ),
                op("c", &[]),
                join(
                    "fan",
                    JoinPolicy::All {
                        on_failed: FailedBranchPolicy::Exclude,
                    },
                    &["left", "c"],
                ),
            ],
        );
        let mut binder = TableBinder::default();
        let mut operations = HashMap::new();
        pass(&mut document, &mut binder, &operations);
        operations.insert("op-a".into(), observed(OperationStatus::Failed, None));
        pass(&mut document, &mut binder, &operations);
        assert_eq!(status_of(&document, "b"), NodeStatus::Skipped);
        assert_eq!(status_of(&document, "left"), NodeStatus::Failed);
        assert_eq!(status_of(&document, "fan"), NodeStatus::Running);
        operations.insert("op-c".into(), observed(OperationStatus::Succeeded, None));
        pass(&mut document, &mut binder, &operations);
        assert_eq!(status_of(&document, "fan"), NodeStatus::Succeeded);
        assert_eq!(
            document.node("fan").unwrap().decision.as_ref().unwrap()["failed"],
            json!(["left"])
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn review_counts_are_one_reading_for_both_gates() {
        let reviewer = |id: &str, status: NodeStatus, result: Option<Value>| NodeState {
            status,
            result,
            ..NodeState::initial(&node(id, "reviewer", &[]))
        };
        let reviewers = [
            reviewer(
                "r1",
                NodeStatus::Succeeded,
                Some(json!({"verdict": "clean"})),
            ),
            reviewer("r2", NodeStatus::Succeeded, Some(json!({"findings": []}))),
            reviewer("r3", NodeStatus::Cancelled, None),
            reviewer("r4", NodeStatus::Blocked, None),
        ];
        let count = count_reviews(reviewers.iter());
        assert_eq!(count.clean, vec!["r1".to_string(), "r2".to_string()]);
        assert!(count.dirty.is_empty());
        assert_eq!(count.uncounted.len(), 2);
        assert!(count.passes());
        let count = count_reviews(reviewers[..1].iter().chain(&reviewers[2..]));
        assert!(!count.passes(), "one clean reviewer is not the floor");
    }
}
