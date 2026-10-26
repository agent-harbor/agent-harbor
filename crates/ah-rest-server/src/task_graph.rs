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
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
    Deferred,
}

impl NodeStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Skipped | Self::Deferred
        )
    }
}

/// The scheduler's record for one node.
///
/// `result` is `Option` and serialized with `skip_serializing_if`, which is the
/// literal implementation of "a `skipped` node's result is ABSENT, not empty or
/// `null`-shaped". A `null` would be a value a dependent could read; absence is
/// the only reading that makes [`render_prompt`] able to refuse.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

/// The durable document: the plan, where every node has got to, and whether
/// admission has stopped.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphDocument {
    #[serde(default)]
    pub graph: TaskGraph,
    #[serde(default)]
    pub nodes: Vec<NodeState>,
    /// Why nothing new is being admitted. `None` means the graph is live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halted: Option<String>,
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
            })
            .collect();
        Self {
            graph,
            nodes,
            halted: None,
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
    settle_running_nodes(document, observed);
    propagate_exclusions(document);
    if document.halted.is_some() {
        return Vec::new();
    }
    admit_ready_nodes(document)
}

fn settle_running_nodes(document: &mut GraphDocument, observed: &HashMap<String, ObservedSession>) {
    let running: Vec<String> = document
        .nodes
        .iter()
        .filter(|node| node.status == NodeStatus::Running)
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
        let dependents: Vec<String> = document
            .nodes
            .iter()
            .filter(|node| {
                !node.status.is_terminal() && node.depends_on.iter().any(|dep| dep == &blocker)
            })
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
    if node.status != NodeStatus::Succeeded {
        return ReviewerVerdict::Uncounted;
    }
    let Some(result) = node.result.as_ref().and_then(Value::as_object) else {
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
    let reviewers: Vec<&NodeState> =
        document.nodes.iter().filter(|node| node.role == "reviewer").collect();

    let verdicts: Vec<(&str, ReviewerVerdict)> = reviewers
        .iter()
        .map(|node| (node.id.as_str(), reviewer_verdict(node)))
        .collect();

    let clean = count_clean_reviewers(verdicts.iter().copied());
    let dirty = verdicts.iter().filter(|(_, verdict)| verdict.is_dirty()).count();
    let uncounted: Vec<UncountedReviewer> = reviewers
        .iter()
        .zip(verdicts.iter())
        .filter(|(_, (_, verdict))| verdict.is_uncounted())
        .map(|(node, _)| UncountedReviewer {
            id: node.id.clone(),
            status: node.status,
            reason: node.reason.clone().or_else(|| {
                (node.status == NodeStatus::Succeeded)
                    .then(|| "succeeded without a readable verdict".to_string())
            }),
        })
        .collect();

    let converged = meets_reviewer_floor(clean) && dirty == 0;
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
}
