// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-facing TaskOrchestrationSDK REST subset.

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::models::InternalSession;
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use crate::workspace_files::{Links, MILESTONE_FILE_LIMIT, MILESTONE_FILE_SUFFIX, WorkspaceFiles};
use ah_core::communication::{ChannelMessage, MessageId, Urgency};
use ah_domain_types::executor_features::RequiredFeature;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{TaskId, TaskLaunchParamsRecord, TaskStore, TeamId, TenantContext};
use ah_rest_api_contract::{
    FilterQuery, RuntimeConfig, RuntimeType, Session, SessionLinks, SessionStatus, SubSessionAgent,
    TaskInfo, TaskSessionInfo, VcsInfo, WorkspaceInfo,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use tokio::sync::Mutex as AsyncMutex;

const SDK_VERSION: &str = "1.0";
pub(super) const MEMORY_FILE_LIMIT_BYTES: u64 = 1024 * 1024;
pub(super) const MEMORY_WORKSPACE_LIMIT_BYTES: u64 = 50 * 1024 * 1024;
static LOOP_STATE_LOCKS: OnceLock<StdMutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> =
    OnceLock::new();

const SDK_CAPABILITIES: &[&str] = &[
    "spawnSession",
    "submitResult",
    "pauseSession",
    "resumeSession",
    "stopSession",
    "cancelSession",
    "branchSession",
    "subscribeEvents",
    "readSession",
    "readTask",
    "readTaskSessions",
    "readMilestones",
    "appendMilestoneEntry",
    "readLoopState",
    "writeLoopState",
    // `pipeline` and `parallel` are deliberately absent: they are CLIENT-SIDE
    // constructors that emit a `TaskGraph` and hand it to `putGraph`. They add
    // no server surface, so advertising them here would be advertising an
    // endpoint that does not exist.
    "readGraph",
    "putGraph",
    // Read-only, and that is the whole point: there is no `writeBudget`. The
    // ceiling is set at task creation and a Manager that wants more asks the
    // user through `feedback.ask`. See `handlers::sdk::read_budget`.
    "budget",
    "contextFiles",
    "feedback",
    "memory",
    "channels.notify",
    "ask",
    // M19. Not a route — `requires` and `tier` are FIELDS on `spawnSession` and
    // on graph nodes. It is advertised anyway because an older server ignores
    // unknown request fields rather than refusing them, so a Manager that sent
    // `requires` to one would have its requirement silently dropped and its
    // Windows build would land on Linux. A client that checks for this string
    // learns the difference; there is no other way to.
    "placement.requirements",
    // Graph-Workflows GW1: durable operations keyed by stable caller keys.
    // Which operation KINDS this server executes, and which contract versions
    // it reads, are reported under `contracts` — a capability string says a
    // route exists, the contract says what may be sent to it.
    "startOperation",
    "readOperation",
    "listOperations",
    "waitOperation",
    "operationEvents",
    "cancelOperation",
    "resumeOperation",
    // Graph-Workflows GW2: resolving an operation blocked on an ambiguous
    // external effect, and the wait-event buffer `wait` operations consume.
    "reconcileOperation",
    "deliverWaitEvent",
    "listWaitEvents",
    "startWorkflowRun",
    "readWorkflowRun",
    "listWorkflowRuns",
    "waitWorkflowRun",
    "cancelWorkflowRun",
];

/// Capabilities only `{manager, supervisor}` may call
/// (`Task-Orchestration-SDK.md` §"Authentication and scope").
///
/// `GET /sdk` OMITS them for every other role so a well-behaved wrapper never
/// offers them. The omission is a convenience, not the boundary: the handlers
/// enforce the gate on the wire regardless of what discovery said.
const ROLE_GATED_CAPABILITIES: &[&str] = &[
    "spawnSession",
    "channels.notify",
    "writeLoopState",
    "putGraph",
    "startOperation",
    "cancelOperation",
    "resumeOperation",
    "reconcileOperation",
    "deliverWaitEvent",
    "startWorkflowRun",
    "cancelWorkflowRun",
];

/// The roles the gated capabilities are open to.
const ORCHESTRATING_ROLES: &[&str] = &["manager", "supervisor"];

/// The capability list one caller may use: everything, minus the gated
/// capabilities when the caller's role is not orchestrating.
fn capabilities_for_role(role: &str) -> Vec<&'static str> {
    let orchestrating = ORCHESTRATING_ROLES.contains(&role);
    SDK_CAPABILITIES
        .iter()
        .copied()
        .filter(|capability| orchestrating || !ROLE_GATED_CAPABILITIES.contains(capability))
        .collect()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkCapabilitiesResponse {
    version: &'static str,
    task_id: String,
    capabilities: Vec<&'static str>,
    /// The wire contracts this server speaks and the operation kinds it can
    /// execute — what a client negotiates against before sending a request
    /// (`Graph-Workflows.md` §"Shared operation API").
    contracts: ah_rest_api_contract::workflow::SdkContracts,
    limits: SdkLimits,
}

/// The ceilings a loop would otherwise discover by hitting one.
///
/// Reported rather than merely enforced because a Manager that can read the
/// graph-node limit can split a plan; a Manager that cannot gets a `400` after
/// it has already spent the tokens composing the graph.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkLimits {
    memory_per_file_bytes: u64,
    memory_total_bytes: u64,
    graph_nodes: usize,
    graph_depth: usize,
    /// The most durable operations one task may hold.
    operations: usize,
    /// The longest one `waitOperation` call holds the request open.
    operation_wait_ms: u64,
    /// The largest script asset a `script` operation may carry, in bytes.
    script_asset_bytes: usize,
    /// The largest result an execution may write, in bytes.
    execution_result_bytes: usize,
    /// The largest wait-event payload accepted, in bytes.
    wait_event_payload_bytes: usize,
    /// How many unconsumed wait events this task may buffer.
    wait_event_buffer: usize,
    /// The most workflow runs one task may hold.
    workflow_runs: usize,
    /// The most node instances one run may materialize.
    workflow_run_instances: usize,
    /// The longest one `waitWorkflowRun` call holds the request open.
    workflow_run_wait_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnSubSessionRequest {
    role: String,
    prompt: String,
    #[serde(default)]
    agent: Option<SubSessionAgent>,
    /// The DAG edges into this session, exactly as the spawner sent them.
    ///
    /// Stored verbatim and never flattened: a spawner that is itself a child
    /// names ITSELF here, so a grandchild records a two-level chain rather than
    /// being re-parented to the root. The chain is what makes a fan-out of a
    /// fan-out visible at all — this campaign observed two agents sharing one
    /// workspace clone while the ledger held three sessions, because the
    /// grandchild registered nowhere.
    ///
    /// Set by the SPAWN HELPER rather than by loop call sites
    /// (`ah-lib/loops/spawn-parentage.ts`); see
    /// `specs/Task-Orchestration-SDK.md` §"Who records parentage".
    #[serde(default)]
    parent_session_ids: Vec<String>,
    #[serde(default)]
    continues_from: Option<String>,
    /// Text placed in front of [`Self::prompt`], separated by a blank line.
    ///
    /// It was called `compactionPrompt`, and the name claimed a behaviour that
    /// does not exist here. The whole of this field's effect is
    /// [`Self::effective_prompt`]'s concatenation: nothing is compacted,
    /// nothing is summarised, and no context window is consulted — with or
    /// without [`Self::continues_from`]. A reader looking for a compaction
    /// surface found this field and concluded one existed, which is the
    /// misreading the rename exists to prevent.
    ///
    /// `compactionPrompt` stays accepted on the wire (`serde(alias)`) so an
    /// older client is not broken by the rename; it means a prompt prefix there
    /// too, because it always did.
    #[serde(default, alias = "compactionPrompt")]
    prompt_prefix: Option<String>,
    #[serde(default)]
    labels: HashMap<String, String>,
    #[serde(default)]
    metadata: Value,
    #[serde(default)]
    timeout_minutes: Option<u64>,
    /// The shape this session's result must have
    /// (`Task-Orchestration-SDK.md` §"Structured results").
    ///
    /// Declaring it here rather than asserting it afterwards is the point: the
    /// server validates `submitResult` synchronously against it and hands the
    /// errors back to the session while it is still running, so the agent
    /// repairs in the context that produced the output.
    #[serde(default)]
    output_schema: Option<Value>,
    /// How many rejected submissions this session may make before it fails.
    ///
    /// Defaults to [`crate::output_schema::DEFAULT_OUTPUT_REPAIR_ATTEMPTS`].
    #[serde(default)]
    output_repair_attempts: Option<u32>,
    /// What this work NEEDS — never what to use
    /// (M19, `Task-Orchestration-SDK.md` §"Requirements, not resources").
    ///
    /// Matched as a conjunction with the `requires` the TASK was created with,
    /// through the EXISTING placement loop, so it can only narrow the
    /// reachable set.
    /// A requirement no fleet member advertises is a
    /// [`ServerError::NoMatchingExecutor`] naming the missing feature, not a
    /// provisioned executor.
    #[serde(default)]
    pub(crate) requires: Vec<RequiredFeature>,
    /// Which class of agent this work deserves, resolved through the task's
    /// `agents[]`.
    ///
    /// The indirection is the point: `heavy` is a judgment about the work,
    /// `o3` would be an escalation. An unknown tier is refused.
    #[serde(default)]
    pub(crate) tier: Option<String>,
    /// How this session's workspace is isolated from its siblings'.
    ///
    /// Absent, the session inherits the working-copy mode of the task's first
    /// session, which for a task that has none (an `ah exec` workflow run) is
    /// in place. A loop that runs siblings which must not see each other's
    /// edits — speculative research exploring answers that exclude one
    /// another — says so here, and each sibling then holds a workspace of its
    /// own, which the daemon releases when the session is stopped or
    /// cancelled. `inherit` continues the session named by
    /// [`Self::continues_from`] in the workspace it holds; see
    /// [`SubSessionWorkingCopy::Inherit`]. Mutually exclusive with
    /// [`Self::workspace`], whose tree outlives the session.
    #[serde(default)]
    pub(crate) working_copy: Option<SubSessionWorkingCopy>,
    /// Where this session works, when not in the task's own workspace
    /// (`crate::sub_session_workspace`).
    #[serde(default)]
    pub(crate) workspace: Option<crate::sub_session_workspace::SubSessionWorkspaceRequest>,
    /// The slot of the task's launch envelope this session takes — the account
    /// the task's creator assigned to it. Refused when the envelope declares no
    /// such slot, and when the task declared no envelope at all.
    #[serde(default)]
    pub(crate) launch_slot: Option<String>,
    /// What this session asks for of its task's execution contract, under the
    /// child narrowing rules (`specs/Execution-Profiles.md` § "Merge and
    /// narrowing rules"): repositories, capabilities and credential references
    /// within the task's grants, a budget carved from what remains of the
    /// task's, a shorter `max-runtime`. Anything wider — or a change to an
    /// envelope field — is refused with field-level diagnostics.
    #[serde(default)]
    pub(crate) execution: Option<ah_config_types::execution_profiles::ExecutionProfileBody>,
    /// Labels only the SERVER may set, applied after the caller's labels have
    /// had every server-owned key stripped.
    ///
    /// Never read from the wire (`serde(skip)`): a spawner that could write a
    /// server-owned label could plant, for example, the `sdk.operation` label a
    /// recovering operation adopts by (`crate::task_operations`). Internal
    /// callers — the operation dispatcher — set it directly.
    #[serde(skip)]
    pub(crate) server_labels: HashMap<String, String>,
    /// Set (by the operation dispatcher only) for an operation's EXECUTION
    /// session: one that runs a pinned script or a registered workflow command
    /// instead of an agent. The value is the execution role
    /// ([`EXECUTION_ROLES`]); like `server_labels`, nothing on the wire can
    /// write it.
    #[serde(skip)]
    pub(crate) execution_role: Option<&'static str>,
}

/// The roles of execution sessions (`script`, `workflow`). They are not
/// sub-session roles: no SDK route can mint one ([`validate_sub_session_role`]
/// refuses them), they spend no model tokens, and an execution session cannot
/// be adopted, branched or reviewed as agent work.
pub(crate) const EXECUTION_ROLES: &[&str] = &["script", "workflow"];

/// The server-owned label naming the session whose workspace a continuation
/// inherited (`workingCopy: "inherit"`).
///
/// Written only by the server, and stripped from a spawner's labels like the
/// other server-owned ones: it is what refuses a second continuation into the
/// same workspace, so a spawner that could write or omit it could defeat that.
pub(crate) const INHERITED_WORKSPACE_LABEL: &str = "sdk.inheritedWorkspaceFrom";

/// The working-copy modes a sub-session may request.
///
/// The spellings are the CLI's `--working-copy` values; [`Self::snapshot_provider`]
/// maps each onto the session-row value the executor provisions from
/// (`crate::executor::cli_working_copy_mode` maps it back for `ah branch create`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum SubSessionWorkingCopy {
    /// Share the task's workspace.
    InPlace,
    /// An isolated copy from the best available snapshot provider.
    Isolated,
    /// A git worktree of the task's repository.
    Worktree,
    /// A copy-on-write overlay of the task's workspace.
    CowOverlay,
    /// Run in the workspace the session named by `continuesFrom` holds, and
    /// take over holding it.
    ///
    /// A one-turn session's work ends with its turn, and its workspace stays
    /// held until a lifecycle action releases it. Continuing that work — the
    /// research an answer kept, driven on with a narrowed brief — needs the
    /// next session to start where the last one's files are, not from a fresh
    /// copy of the task. The predecessor must belong to the same task and have
    /// ended its turn (two live agents in one working tree is the interference
    /// isolation exists to prevent); the daemon then hands the workspace's
    /// release over to the continuation, so cancelling the continuation
    /// releases it and cancelling the predecessor no longer does.
    Inherit,
}

impl SubSessionWorkingCopy {
    /// The `workspace.snapshot_provider` value the executor provisions from.
    pub(crate) fn snapshot_provider(self) -> &'static str {
        match self {
            Self::InPlace => "in_place",
            Self::Isolated => "isolated",
            Self::Worktree => "git_worktree",
            Self::CowOverlay => "cow_overlay",
            // The executor provisions nothing for an inherited workspace: it
            // is already there, held by the predecessor until it is handed
            // over.
            Self::Inherit => "in_place",
        }
    }
}

impl SpawnSubSessionRequest {
    /// The request a durable `session` operation dispatches
    /// (`handlers::operations`).
    ///
    /// Built here because the fields are private to this module, and because
    /// what an operation may NOT set is part of the envelope: no agent is named
    /// (the tier or the task's own agent decides), no caller label survives
    /// (`labels` is empty), and the operation's identity rides only in
    /// `server_labels`, which nothing on the wire can write.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_operation(
        role: String,
        prompt: String,
        parent_session_ids: Vec<String>,
        metadata: Value,
        timeout_minutes: Option<u64>,
        output_schema: Option<Value>,
        output_repair_attempts: Option<u32>,
        requires: Vec<RequiredFeature>,
        tier: Option<String>,
        server_labels: HashMap<String, String>,
    ) -> Self {
        Self {
            role,
            prompt,
            agent: None,
            parent_session_ids,
            continues_from: None,
            prompt_prefix: None,
            labels: HashMap::new(),
            metadata,
            timeout_minutes,
            output_schema,
            output_repair_attempts,
            requires,
            tier,
            // An operation works in the task's own workspace and takes no
            // launch slot, like a graph node: both are a loop's choices.
            working_copy: None,
            workspace: None,
            launch_slot: None,
            execution: None,
            server_labels,
            execution_role: None,
        }
    }

    /// The request a `script` or `workflow` operation dispatches: an
    /// EXECUTION session, admitted through the same envelope as any
    /// sub-session — placement inside the task's fleet, the spend lock, the
    /// parentage checks — and run by the executor from the operation's
    /// durable record rather than by an agent.
    ///
    /// It works in the task's own workspace, in place: the executor provisions
    /// no copy for it, and the program sees the files the task's sessions see.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_execution(
        role: &'static str,
        description: String,
        parent_session_ids: Vec<String>,
        metadata: Value,
        output_schema: Option<Value>,
        requires: Vec<RequiredFeature>,
        server_labels: HashMap<String, String>,
    ) -> Self {
        Self {
            role: role.to_string(),
            prompt: description,
            agent: None,
            parent_session_ids,
            continues_from: None,
            prompt_prefix: None,
            labels: HashMap::new(),
            metadata,
            timeout_minutes: None,
            output_schema,
            // Nobody repairs a program's output: it is validated once, at the
            // end of the run, by the executor and again at the boundary.
            output_repair_attempts: None,
            requires,
            tier: None,
            working_copy: Some(SubSessionWorkingCopy::InPlace),
            workspace: None,
            launch_slot: None,
            // An execution session narrows nothing: it runs under its task's
            // contract as admitted.
            execution: None,
            server_labels,
            execution_role: Some(role),
        }
    }

    /// The prompt the spawned session actually receives.
    ///
    /// The WHOLE of what [`Self::prompt_prefix`] does, which is why it is one
    /// named function rather than three lines inline: a field whose only
    /// behaviour is "is placed in front of the prompt" should have exactly one
    /// place where a reader can confirm that, and a test should be able to pin
    /// it without booting a server.
    ///
    /// No compaction, no summarisation, no context-window arithmetic — with or
    /// without [`Self::continues_from`]. If a compaction surface is ever added,
    /// it will be a different field and this function will still say so.
    #[must_use]
    pub(crate) fn effective_prompt(&self) -> String {
        match self.prompt_prefix.as_deref() {
            Some(prefix) => format!("{prefix}\n\n{}", self.prompt),
            None => self.prompt.clone(),
        }
    }
}

/// `POST /api/v1/sessions/{id}/result` body — any JSON the session produced.
///
/// Deliberately `Value` rather than a typed envelope: what a result IS, is
/// whatever the spawner's `outputSchema` says. A wrapper here would be a second
/// schema nobody declared.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitResultAccepted {
    accepted: bool,
}

/// The `422` body: the concrete failing paths, and what budget is left.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitResultRejected {
    accepted: bool,
    errors: Vec<crate::output_schema::SchemaViolation>,
    attempts_remaining: u32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoopStateReadResponse {
    state_json: Value,
    etag: String,
}

#[derive(Debug, Serialize)]
pub struct LoopStateWriteResponse {
    etag: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppendMilestoneEntryRequest {
    #[serde(rename = "type")]
    entry_type: String,
    milestone_id: String,
    #[serde(default)]
    payload: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppendMilestoneEntryResponse {
    file: String,
    milestone_id: String,
    entry_type: String,
    appended_bytes: usize,
}

#[derive(Debug, Deserialize)]
pub struct MemoryWriteRequest {
    content: String,
}

#[derive(Debug, Deserialize)]
pub struct MemoryAppendRequest {
    entry: String,
}

#[derive(Debug, Deserialize)]
pub struct MemorySearchRequest {
    query: String,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryFileResponse {
    filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    size: u64,
    etag: String,
}

#[derive(Debug, Serialize)]
pub struct MemorySearchResponse {
    results: Vec<MemorySearchMatch>,
}

#[derive(Debug, Serialize)]
pub struct MemorySearchMatch {
    filename: String,
    snippet: String,
    score: f64,
}

#[derive(Debug, Deserialize)]
pub struct NotificationLink {
    label: String,
    href: String,
}

#[derive(Debug, Deserialize)]
pub struct SendNotificationRequest {
    category: String,
    urgency: String,
    title: String,
    body: String,
    #[serde(default)]
    links: Vec<NotificationLink>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendNotificationResponse {
    id: String,
    delivered: bool,
    error: Option<String>,
}

pub async fn discover_sdk(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<SdkCapabilitiesResponse>> {
    let kinds =
        crate::handlers::operations::executable_kinds(&state, &tenant_ctx, &sdk.task_id).await?;
    Ok(Json(SdkCapabilitiesResponse {
        version: SDK_VERSION,
        capabilities: capabilities_for_role(&sdk.role),
        task_id: sdk.task_id,
        contracts: ah_rest_api_contract::workflow::sdk_contracts(&kinds),
        limits: SdkLimits {
            memory_per_file_bytes: MEMORY_FILE_LIMIT_BYTES,
            memory_total_bytes: MEMORY_WORKSPACE_LIMIT_BYTES,
            graph_nodes: crate::task_graph::MAX_GRAPH_NODES,
            graph_depth: crate::task_graph::MAX_GRAPH_DEPTH,
            operations: crate::task_operations::MAX_OPERATIONS_PER_TASK,
            operation_wait_ms: crate::task_operations::MAX_WAIT_MILLIS,
            script_asset_bytes: ah_rest_api_contract::workflow::MAX_SCRIPT_ASSET_BYTES,
            execution_result_bytes: crate::task_operations::MAX_EXECUTION_RESULT_BYTES,
            wait_event_payload_bytes: ah_rest_api_contract::workflow::MAX_WAIT_EVENT_PAYLOAD_BYTES,
            wait_event_buffer: state.config.operations.wait_event_buffer,
            workflow_runs: crate::workflow_run::MAX_RUNS_PER_TASK,
            workflow_run_instances: crate::workflow_run::MAX_INSTANCES_PER_RUN,
            workflow_run_wait_ms: crate::handlers::workflow_runs::MAX_RUN_WAIT_MILLIS,
        },
    }))
}

// ---------------------------------------------------------------------------
// The spend budget — `Task-Orchestration-SDK.md` §"Spend budget", M17
// ---------------------------------------------------------------------------

/// Read the ceiling this task was created with.
///
/// The ceiling rides in the create-task `labels` map, which every session
/// created at task creation carries a copy of (see
/// `handlers::tasks::create_task`). Reading it back off those sessions rather
/// than out of a second in-memory registry is what makes it survive a daemon
/// restart: a campaign that lost its ceiling on restart would become uncapped
/// exactly when a long run is most expensive.
///
/// Sub-sessions cannot reintroduce it — [`create_sub_session`] refuses a spawn
/// carrying a budget label — so the only writer is task creation.
pub(crate) fn task_budget_ceiling(
    sessions: &[Session],
) -> ServerResult<crate::budget::BudgetCeiling> {
    for session in sessions {
        match crate::budget::BudgetCeiling::from_labels(&session.task.labels) {
            Ok(Some(ceiling)) => return Ok(ceiling),
            Ok(None) => continue,
            // Refused at task creation, so this is only reachable for a row
            // written before that check existed. Uncapped is the wrong answer
            // and zero is worse; report it.
            Err(detail) => {
                return Err(ServerError::Internal(format!(
                    "this task's spend ceiling is unreadable: {detail}"
                )));
            }
        }
    }
    Ok(crate::budget::BudgetCeiling::uncapped())
}

/// Fold the task's sessions, already fetched, and their event logs into the
/// reported budget.
///
/// Derived on every read rather than booked incrementally — see
/// [`crate::budget`] for why.
///
/// **One batched read, not N.** Deriving spend costs an event-log load per
/// session, and this runs on every `GET /budget`, every `ask` and every
/// `create_sub_session` — so one `advance_graph` pass over N sessions admitting
/// K nodes issued O(N + K·N) individual loads under M17, which is what made
/// `GET /budget` degrade linearly in sessions × events with no cap behind it.
/// The N+1 is not inherent to deriving: `get_session_events_batch` collapses it
/// to O(1 + K) round trips, and the persistent store implements it as a single
/// query. The per-ADMISSION re-read stays, deliberately — it is what lets the
/// second node in a batch see the first node's fresh reservation without a
/// budget lock — but each re-read is now one call rather than N.
async fn task_budget_snapshot_for(
    state: &AppState,
    sessions: &[Session],
) -> ServerResult<crate::budget::BudgetSnapshot> {
    let ceiling = task_budget_ceiling(sessions)?;
    let spends: Vec<crate::budget::SessionSpend> = session_spends(state, sessions, ceiling.unit)
        .await
        .into_iter()
        .map(|(spend, _)| spend)
        .collect();
    Ok(crate::budget::snapshot(&ceiling, &spends))
}

/// Each session's spend in `unit`, read off its event log (one batched read),
/// with its latest status, in the order of `sessions`: the derivation behind a task's budget and a
/// binding's ledger (`crate::binding_ledger`), which must agree on what a
/// session spent.
pub(crate) async fn session_spends(
    state: &AppState,
    sessions: &[Session],
    unit: crate::budget::BudgetUnit,
) -> Vec<(crate::budget::SessionSpend, SessionStatus)> {
    let session_ids: Vec<String> = sessions.iter().map(|session| session.id.clone()).collect();
    let batched = read_session_events(state, &session_ids).await;
    spends_from_events(sessions, &batched, unit)
}

/// Read the events of `session_ids` in one batched call.
///
/// The fallback for a failed batch is per session, so one unreadable session
/// costs its own spend and not the task's (see [`session_spends`]).
pub(crate) async fn read_session_events(
    state: &AppState,
    session_ids: &[String],
) -> HashMap<String, Vec<ah_rest_api_contract::SessionEvent>> {
    // A failed BATCH is not an empty task. The default `get_session_events_batch`
    // fails the whole call on the first session that errors, so treating the
    // error as "no events anywhere" would report zero spend for a task whose
    // logs merely could not be read — which uncaps it in effect. On failure it
    // degrades to exactly the per-session `unwrap_or_default` M17 used, so one
    // unreadable session costs its own spend and not the task's.
    match state.session_store.get_session_events_batch(session_ids).await {
        Ok(batched) => batched,
        Err(error) => {
            tracing::warn!(%error, "batched budget event read failed; falling back per session");
            let mut per_session = HashMap::with_capacity(session_ids.len());
            for session_id in session_ids {
                per_session.insert(
                    session_id.clone(),
                    state.session_store.get_session_events(session_id).await.unwrap_or_default(),
                );
            }
            per_session
        }
    }
}

/// Each session's spend in `unit`, computed from events already read.
///
/// Pure: the one batched read is [`read_session_events`], so a caller that
/// needs both the snapshot and the enrichment reads the events once.
pub(crate) fn spends_from_events(
    sessions: &[Session],
    batched: &HashMap<String, Vec<ah_rest_api_contract::SessionEvent>>,
    unit: crate::budget::BudgetUnit,
) -> Vec<(crate::budget::SessionSpend, SessionStatus)> {
    let ceiling = crate::budget::BudgetCeiling { unit, total: None };
    let mut spends = Vec::with_capacity(sessions.len());
    for session in sessions {
        let events: &[ah_rest_api_contract::SessionEvent] =
            batched.get(&session.id).map_or(&[], Vec::as_slice);
        let status = crate::handlers::tasks::latest_session_status(events)
            .unwrap_or_else(|| session.status.clone());
        let role = session
            .task
            .labels
            .get("sdk.role")
            .cloned()
            .unwrap_or_else(|| String::from("unknown"));
        // An ask reports no token counts — there is no provider `usage` block
        // behind a browser fan-out — so it carries its charge as a label. Every
        // other session is measured from its own event log.
        //
        // The role gate is a SECURITY boundary, not a tidiness one. A spawner
        // chooses its child's labels, so without it a prompt-injected Manager
        // could stamp `ask.budgetTokens` on an ordinary sub-session and rewrite
        // its own spend — a negative value would inflate the headroom outright.
        // Only `record_ask_session` writes this label, and `ask` is not a role
        // `validate_sub_session_role` will mint, so a labelled sub-session
        // cannot reach this branch. `max(0.0)` is the belt to that brace.
        // An ask's charge is a TOKEN estimate with no model behind it, so a usd
        // ceiling cannot price it (asks are refused under one; see `ask`) and a
        // recorded one marks the task's spend unpriced rather than free.
        let reading = if role == crate::budget::ASK_ROLE {
            let charge = session
                .task
                .labels
                .get(crate::budget::ASK_CHARGE_LABEL)
                .and_then(|raw| raw.parse::<f64>().ok())
                .filter(|charge| charge.is_finite())
                .map(|charge| charge.max(0.0))
                .unwrap_or_else(|| crate::budget::session_tokens(events) as f64);
            crate::budget::SessionSpendReading {
                actual: if ceiling.unit == crate::budget::BudgetUnit::Tokens {
                    charge
                } else {
                    0.0
                },
                unpriced: ceiling.unit != crate::budget::BudgetUnit::Tokens,
            }
        } else {
            crate::budget::session_spend(ceiling.unit, events, &session.agent.model)
        };
        // The reservation, in the ceiling's unit. A model the table does not
        // price reserves nothing and marks the spend unpriced, which admits
        // nothing further — never an invented rate.
        let (estimate, unpriced_estimate) =
            match crate::budget::role_estimate(ceiling.unit, &role, &session.agent.model) {
                Ok(estimate) => (estimate, false),
                Err(_) => (0.0, true),
            };
        let terminal = crate::budget::is_terminal(status.clone());
        spends.push((
            crate::budget::SessionSpend {
                role,
                terminal,
                actual: reading.actual,
                estimate,
                unpriced: reading.unpriced || (unpriced_estimate && !terminal),
            },
            status,
        ));
    }
    spends
}

/// `GET /api/v1/tasks/{id}/budget` — the ceiling, the spend, and the headroom.
///
/// **There is no writing counterpart, deliberately.** Spend is an infrastructure
/// decision, like the fleet or the model: it is set at task creation, and a
/// Manager that wants more asks the user through `feedback.ask`. The refusal is
/// enforced in three places rather than by the mere absence of a route — the SDK
/// allowlist admits `GET` only, [`create_sub_session`] refuses a spawn carrying
/// a budget label, and `budget` is a forbidden graph-node field — because "no
/// setter exists" is a property a later author can undo by accident, while three
/// explicit refusals are three tests they have to delete.
///
/// **Not role-gated.** A reviewer that can see the ceiling coming can write a
/// shorter review; one that cannot takes a `429` mid-round. Reading is the whole
/// point of the endpoint.
pub(crate) async fn read_budget(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<crate::spend_dispatch::TaskBudgetReport>> {
    ensure_sdk_task(&sdk, &task_id)?;
    let sessions = task_sessions(&state, &tenant_ctx, &task_id).await?;
    let target = crate::spend_dispatch::task_target(&state, &tenant_ctx, &task_id).await?;
    // ONE batched event-log read serves the snapshot and the enrichment
    // (scope status, warning, cache stats, and the reservations the
    // organization's other in-flight work holds): all are derived from it.
    let read = crate::spend_dispatch::read_scope(&state, &tenant_ctx, &target, &sessions).await?;
    let ceiling = task_budget_ceiling(&sessions)?;
    let spends: Vec<crate::budget::SessionSpend> =
        spends_from_events(&sessions, &read.events, ceiling.unit)
            .into_iter()
            .map(|(spend, _)| spend)
            .collect();
    let snapshot = crate::budget::snapshot(&ceiling, &spends);
    let facts = crate::spend_dispatch::facts_from_events(&sessions, &read.events);
    Ok(Json(
        crate::spend_dispatch::task_budget_report(
            &state,
            &target,
            facts,
            &read.in_flight,
            snapshot,
        )
        .await?,
    ))
}

/// The credential `POST /api/v1/tasks/{id}/sdk-token` hands back.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MintTaskSdkTokenResponse {
    /// The value to send as `Authorization: AhSdkToken <token>`.
    pub token: String,
    /// The task the token is scoped to — echoed so a caller that minted for a
    /// task id it computed cannot silently use a token for a different one.
    pub task_id: String,
    /// The `AH_SDK_BASE_URL` a wrapper should pair with the token, when this
    /// server knows its own reachable address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

/// `POST /api/v1/tasks/{id}/sdk-token` — mint a task-scoped SDK token.
///
/// The SDK's whole authorization model is "a token names one task", so
/// something has to turn REST authority into that token. Before this route the
/// only minter was the session-launch path, which meant a trusted local caller
/// with a task but no agent session — `ah exec` running a workflow — had no way
/// to obtain a credential at all, and exported the REST API key under
/// `AH_SDK_TOKEN` instead. Those are different credentials: the SDK middleware
/// wants an `AhSdkToken` JWT carrying `sdk` scope and a `taskId` claim, so the
/// substitution never authorized anything, and against a local daemon
/// (`AuthMethod::None`) the API key is empty as well.
///
/// **Authorization.** Normal REST auth, and deliberately NOT the SDK
/// allowlist — see the `/sdk-token` arm in [`crate::sdk_auth`]. A token scoped
/// to task A must not be able to mint one for task B, and minting returns a
/// credential that outlives the request, so the caller has to hold real REST
/// authority rather than a derived task credential.
///
/// The task is looked up through the caller's tenant first, so minting for a
/// task another tenant owns is a 404 rather than a token.
pub async fn mint_task_sdk_token(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<(StatusCode, Json<MintTaskSdkTokenResponse>)> {
    // Tenant-scoped lookup: a task this tenant does not own is TaskNotFound,
    // never a minted credential.
    let _task = task_record(&state, &tenant_ctx, &task_id).await?;
    // The team hint rides from the TASK's own scope, not the caller's active
    // team selection — the token authorizes work on this task, so the task is
    // the authority on which team owns it.
    let owning_team = task_team_scope(&state, &tenant_ctx, &task_id).await?;

    let token = state.sdk_tokens.mint_manager_token_for_scope(
        &task_id,
        Some(tenant_ctx.org_id().as_ref()),
        owning_team.as_ref().map(TeamId::as_str),
    )?;

    Ok((
        StatusCode::CREATED,
        Json(MintTaskSdkTokenResponse {
            token,
            task_id,
            base_url: crate::sdk_auth::sdk_base_url_for_state(&state),
        }),
    ))
}

pub async fn spawn_sub_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(request): Json<SpawnSubSessionRequest>,
) -> ServerResult<(StatusCode, Json<TaskSessionInfo>)> {
    ensure_sdk_task(&sdk, &task_id)?;
    let info = create_sub_session(&state, &tenant_ctx, &task_id, request).await?;
    Ok((StatusCode::CREATED, Json(info)))
}

/// The priority of the session that spawns a sub-session, when it exists.
async fn spawner_session_priority(
    state: &AppState,
    spawner_id: &str,
) -> ServerResult<Option<ah_domain_types::SessionPriority>> {
    Ok(state
        .session_store
        .get_session(spawner_id)
        .await
        .map_err(|error| {
            ServerError::Internal(format!(
                "failed to read spawning session {spawner_id} for its priority: {error:#}"
            ))
        })?
        .map(|spawner| spawner.session.priority))
}

/// Create a sub-session inside the task's envelope.
///
/// Extracted from [`spawn_sub_session`] because the task-graph scheduler
/// (`Task-Orchestration-SDK.md` §"Task graphs", M16) admits nodes through the
/// SAME path. That is not a convenience: "graph nodes inherit the task's
/// infrastructure envelope" is a property of the code that decides the agent,
/// runtime, workspace, sandbox and provider, and a second copy of it would
/// eventually decide differently.
pub(crate) async fn create_sub_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: SpawnSubSessionRequest,
) -> ServerResult<TaskSessionInfo> {
    // Boxed, as the task-graph scheduler's call is (`operations.rs`): the
    // admission future is large, and held inline it grows the spawn handler's
    // future past a test thread's stack in a debug build.
    Box::pin(create_sub_session_admitted(
        state, tenant_ctx, task_id, request,
    ))
    .await
    .map(|(info, _)| info)
}

/// [`create_sub_session`], also answering the execution contract the session
/// was admitted under (`None` for a task admitted before contracts existed).
///
/// The admission itself runs boxed. It is the widest future on every route
/// that spawns a sub-session (the SDK handler, the task-graph scheduler, the
/// operation dispatcher), and inlined, its unoptimized poll frame and state
/// were copied into each of those callers' own futures and frames — enough,
/// stacked, to overflow a 2 MiB thread stack in a debug build. Boxed, every
/// caller holds a pointer.
pub(crate) async fn create_sub_session_admitted(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: SpawnSubSessionRequest,
) -> ServerResult<(TaskSessionInfo, Option<String>)> {
    Box::pin(admit_sub_session(state, tenant_ctx, task_id, request)).await
}

/// The body of [`create_sub_session_admitted`].
async fn admit_sub_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: SpawnSubSessionRequest,
) -> ServerResult<(TaskSessionInfo, Option<String>)> {
    let task_id = task_id.to_string();
    let tenant_ctx = tenant_ctx.clone();
    let state = state.clone();
    // A hosted deployment places the sub-session on the task's executor fleet
    // and never runs it here (Hosted-Tenant-Isolation.md "Hosted session
    // placement"); one with no executor gateway runs nothing.
    let hosted = crate::hosted_placement::refuse_unavailable_execution(&state.config)?
        == crate::hosted_placement::SessionExecution::OrgExecutor;
    match request.execution_role {
        // An execution session's role is set by the dispatcher, never the
        // wire, and must be the execution role it names.
        Some(role) if EXECUTION_ROLES.contains(&role) && request.role == role => {}
        Some(role) => {
            return Err(ServerError::Internal(format!(
                "execution session requested with role '{}' for execution '{role}'",
                request.role
            )));
        }
        None => validate_sub_session_role(&request.role)?,
    }
    // A hosted execution session runs its operation's pinned program on an
    // organization executor that advertises `operations.program`, which is
    // handed an `ExecuteOperation` built from the operation's durable record
    // (`specs/Graph-Workflows.md`, "Operation executions on an organization's
    // executor"). The record is read now, before anything is recorded: it
    // decides where the session may be placed.
    let hosted_execution = match request.execution_role.filter(|_| hosted) {
        Some(_) => Some(Box::new(
            Box::pin(hosted_execution_operation(
                &state,
                &tenant_ctx,
                &task_id,
                &request,
            ))
            .await?,
        )),
        None => None,
    };
    if request.prompt.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "sub-session prompt cannot be empty".to_string(),
        ));
    }
    // `workingCopy` and `workspace` are two different answers to "where does
    // this session work", with different owners of the tree: a `workingCopy`
    // workspace is held by the daemon and released when the session is stopped
    // or cancelled (or handed over by `inherit`), a `workspace` one outlives the
    // session and is released by the loop with the cleanup token on the
    // session record. A request naming both would leave it ambiguous which of
    // those lifecycles the tree follows, so it is refused rather than one
    // silently winning.
    if request.working_copy.is_some() && request.workspace.is_some() {
        return Err(ServerError::BadRequest(
            "workingCopy and workspace are mutually exclusive: workingCopy asks for a workspace \
             the daemon holds and releases with the session, workspace for one the loop \
             releases with its cleanup token; name one"
                .to_string(),
        ));
    }
    let task = task_record(&state, &tenant_ctx, &task_id).await?;
    let owning_team = task_team_scope(&state, &tenant_ctx, &task_id).await?;
    require_tenant_parent_sessions(
        &state,
        &tenant_ctx,
        &request.parent_session_ids,
        request.continues_from.as_deref(),
        owning_team.as_ref(),
    )
    .await?;

    // The ceiling is an infrastructure knob, and a sub-session may not name one
    // — the same rule and the same refusal shape as naming an agent, a model or
    // an executor. It matters more here than elsewhere: the ceiling is READ back
    // off the task's session labels, so a spawn that carried one would not merely
    // be ignored, it would raise the task's budget.
    for key in crate::budget::BUDGET_TOTAL_LABELS
        .iter()
        .chain(crate::budget::BUDGET_UNIT_LABELS.iter())
    {
        if request.labels.contains_key(*key) {
            return Err(ServerError::BadRequest(format!(
                "a sub-session may not name '{key}'. The spend ceiling is set at task creation \
                 and no SDK route raises it; ask the user through feedback.ask"
            )));
        }
    }

    // Admission — the per-task lock and the spend ceiling, in ONE place that
    // every route admitting work into this task goes through. See
    // [`admit_into_task_envelope`].
    //
    // WHICH AGENT is decided first, because admission prices the reservation
    // at the agent's model under a usd ceiling (EP14). One rule, in one place,
    // for every route that admits work into a task's envelope; see
    // [`resolve_envelope_agent`]. A sub-session MAY inherit the task's own
    // agent, because the task named it at creation; a branched session may not
    // inherit its PARENT's, because a parent session is not a statement about
    // what the branch should run. That difference is the `inherit` argument
    // and nothing else. The task's FIRST session is what it inherits, and no
    // admission changes which session is first, so this read needs no lock.
    //
    // An execution session runs no agent at all. Its record still carries an
    // agent choice (the session shape requires one): the task's own, or the
    // deployment default for a task that names none — a task an `ah exec`
    // program opened — under a display name saying it runs none. Nothing reads
    // it to launch anything, and the SDK's session views withhold it
    // (`crate::placement::redact_tier_backed_agent`).
    let envelope_template = task_sessions(&state, &tenant_ctx, &task_id).await?;

    // NSP5 (`specs/Named-Starting-Points.md` § "Eligibility at admission
    // (NSP5)", manager decision 2026-11-21): no SDK sub-session, task-graph
    // node or operation session is started under a session prepared from a
    // named starting point, whose contracted view is an access boundary this
    // child would be placed outside of (the task's request directory, or a
    // starting point of its own). Its ancestry is read from the server's
    // records: the task, its first session's recorded lineage, and the
    // sessions the spawn names. Checked before the spend admission, so a
    // refused child reserves, records and places nothing.
    let lineage: Vec<String> = envelope_template
        .first()
        .map(|session| session.id.clone())
        .into_iter()
        .chain(request.parent_session_ids.iter().cloned())
        .chain(request.continues_from.iter().cloned())
        .collect();
    Box::pin(crate::admission::refuse_named_starting_point_descendant(
        &state.db,
        tenant_ctx.org_id().as_ref(),
        &task_id,
        &lineage,
    ))
    .await?;
    // Nor is one started that would run without a limit of the task
    // (`crate::task_limits`), for the same reasons at the same place.
    Box::pin(crate::task_limits::refuse_work_without_the_tasks_limits(
        &state.db,
        &state.db,
        &tenant_ctx,
        Some(&task_id),
        crate::task_limits::Entry::New("a sub-session"),
    ))
    .await?;

    let AgentResolution { agent, tier } = match request.execution_role {
        Some(role) => {
            let mut agent = envelope_template
                .first()
                .map(|session| session.agent.clone())
                .unwrap_or_else(|| configured_default_agent(&state.config.execution));
            agent.display_name = Some(format!("{role} execution (runs no agent)"));
            ah_domain_types::manager_feed_launch::remove_manager_launch_settings(
                &mut agent.settings,
            );
            AgentResolution { agent, tier: None }
        }
        None => {
            let mut resolved = resolve_envelope_agent(
                &state,
                &task_id,
                request.agent.as_ref(),
                request.tier.as_deref(),
                envelope_template.first().map(|session| &session.agent),
                "sub-session",
                "spawnSession",
            )?;
            // An agent taken from the task's own (inherited or a tier's entry)
            // never carries the Manager's own launch settings: a sub-session is
            // not a process of its baseline conversation
            // (`specs/Manager-Agent.md` § "the proxy-fed baseline host") and
            // starts as an ordinary session. The launch ignores them too, for a
            // session stored with them (`executor::ignore_manager_settings`).
            ah_domain_types::manager_feed_launch::remove_manager_launch_settings(
                &mut resolved.agent.settings,
            );
            resolved
        }
    };
    let admitted = match request.execution_role {
        // An execution session runs a script or a registered command, never a
        // model: its role reserves nothing in either unit, so the placeholder
        // agent's model is never priced (see `crate::budget::role_estimate`).
        Some(role) => {
            admit_sub_session_in_task(
                &state,
                &tenant_ctx,
                &task_id,
                role,
                &agent.model,
                &format!("a '{role}' execution"),
            )
            .await?
        }
        None => {
            admit_into_task_envelope(
                &state,
                &tenant_ctx,
                &task_id,
                &request.role,
                &agent.model,
                "sub-session",
            )
            .await?
        }
    };
    let existing = &admitted.existing;

    // A continuation that inherits its predecessor's workspace. Resolved
    // against the task's own sessions, so a session of another task can never
    // hand its working tree over.
    let inherited = match request.working_copy {
        Some(SubSessionWorkingCopy::Inherit) => {
            let predecessor_id = request.continues_from.as_deref().ok_or_else(|| {
                ServerError::BadRequest(
                    "workingCopy \"inherit\" continues the workspace of the session named by \
                     continuesFrom; name the session to continue"
                        .to_string(),
                )
            })?;
            let predecessor =
                existing.iter().find(|session| session.id == predecessor_id).ok_or_else(|| {
                    ServerError::BadRequest(format!(
                        "continuesFrom '{predecessor_id}' is not a session of task {task_id}; \
                         only a session of the same task can hand over its workspace"
                    ))
                })?;
            // A workspace is handed over once. A second continuation of the
            // same predecessor would be a second agent in the tree the first
            // continuation is working in (and cancelling the first would
            // delete it from under the second); the work goes on by
            // continuing the session that holds the workspace now.
            if let Some(holder) = existing.iter().find(|session| {
                session.task.labels.get(INHERITED_WORKSPACE_LABEL).map(String::as_str)
                    == Some(predecessor_id)
            }) {
                return Err(ServerError::Conflict(format!(
                    "session '{predecessor_id}''s workspace was already inherited by session \
                     '{}', which holds it now; continue that session instead",
                    holder.id
                )));
            }
            if !predecessor.status.is_terminal() {
                return Err(ServerError::Conflict(format!(
                    "session '{predecessor_id}' is still {}; its workspace can be inherited once \
                     its turn has ended, because two live agents in one working tree is the \
                     interference isolation exists to prevent",
                    predecessor.status
                )));
            }
            Some((predecessor_id.to_string(), predecessor.workspace.clone()))
        }
        _ => None,
    };

    let template = existing.first();
    // A task bounded by a tool allow-list spawns only sub-sessions that run
    // under it (the session below inherits it), so a sub-session agent whose
    // launcher cannot enforce the list is refused here rather than at launch.
    if request.execution_role.is_none()
        && template.is_some_and(|session| session.allowed_tools.is_some())
        && !agent.agent.software.supports_tool_allow_list()
    {
        return Err(ServerError::BadRequest(format!(
            "task {task_id} runs under a tool allow-list (allowedTools), which a '{}' \
             sub-session cannot enforce",
            agent.agent.software.cli_arg()
        )));
    }
    // A placed sub-session is given a copy of the task's sandbox and runs on
    // an executor whose launch carries none of it (`hosted_placement`).
    if hosted {
        crate::hosted_placement::refuse_restrictions_a_placed_launch_drops(
            template.and_then(|session| session.sandbox.as_ref()),
            crate::hosted_placement::PLACED_COPY_INSTEAD,
        )
        .map_err(ServerError::BadRequest)?;
    }
    // On this server too it runs under that copy, maybe with another agent. An
    // operation's run asks for itself (`operation_execution::sandbox_for`).
    if request.execution_role.is_none() {
        if let Some(why) = crate::handlers::tasks::sandbox_profile_problem(
            template.and_then(|session| session.sandbox.as_ref()),
        ) {
            return Err(ServerError::BadRequest(why));
        }
        if let Some(why) = crate::handlers::tasks::path_lists_problem(
            template.and_then(|session| session.sandbox.as_ref()),
            std::slice::from_ref(&agent),
        ) {
            return Err(ServerError::BadRequest(why));
        }
    }
    let session_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let workspace_path = match inherited.as_ref() {
        Some((_, workspace)) => workspace.mount_path.clone(),
        None => task
            .workspace_path
            .clone()
            .or_else(|| template.map(|session| session.workspace.mount_path.clone()))
            .unwrap_or_else(|| ".".to_string()),
    };

    // A declared schema is compiled HERE, where the caller declared it. A schema
    // nobody can evaluate must not become the sub-session's problem to discover
    // at submission time — that would fail the session that obeyed it and say
    // nothing about the request that was actually wrong.
    if let Some(schema) = request.output_schema.as_ref() {
        crate::output_schema::compile(schema).map_err(|err| {
            ServerError::BadRequest(format!("outputSchema is not a valid JSON Schema: {err}"))
        })?;
    }
    if request.output_repair_attempts.is_some() && request.output_schema.is_none() {
        return Err(ServerError::BadRequest(
            "outputRepairAttempts has no meaning without an outputSchema".to_string(),
        ));
    }

    // A spawner that names `ah.launch.*` or `ah.workspace.*` is trying to choose
    // its own launcher flags or name a workspace the server never provisioned:
    // refused, with the same answer every session-creating route gives.
    crate::sub_session_workspace::refuse_server_owned_launch_labels(&request.labels)
        .map_err(ServerError::BadRequest)?;
    let mut labels = request.labels.clone();
    // Strip the result labels the SERVER owns, and the inherited-workspace
    // record. A spawner that could pre-write its child's `sdk.result` would be
    // manufacturing the child's verdict, which is exactly what a declared shape
    // exists to prevent; one that could write or omit
    // `sdk.inheritedWorkspaceFrom` could defeat the once-only hand-over.
    labels.retain(|key, _| {
        !crate::output_schema::is_server_owned_label(key) && key != INHERITED_WORKSPACE_LABEL
    });
    // Then the labels only the server sets (an operation's identity), which
    // no caller could have written: they arrive through `server_labels`.
    labels.extend(request.server_labels.clone());

    // The launch slot this session takes. Checked here against the envelope
    // stored on the task row, so a bad slot is the request's own refusal; the
    // executor renders the launch itself from that same stored envelope when
    // it starts the session (`crate::sub_session_workspace::launch_plan`) —
    // and applies the envelope's task-wide flags to every session of the task,
    // slot or not.
    //
    // Under an execution contract the envelope is the contract's
    // `sub-sessions` field — what the task was admitted with — and the slot's
    // settings are recorded in the child's contract.
    let parent_contract =
        crate::admission::contract_for_task(&state.db, tenant_ctx.org_id().as_ref(), &task_id)
            .await?;
    let mut launch_slot = None;
    if let Some(slot) = request.launch_slot.as_deref() {
        let envelope = match &parent_contract {
            Some(contract) => contract
                .contract
                .fields
                .sub_sessions
                .as_ref()
                .map(|object| {
                    serde_json::from_value::<ah_rest_api_contract::SubSessionLaunchEnvelope>(
                        Value::Object(object.clone()),
                    )
                    .map_err(|error| {
                        ServerError::Internal(format!(
                            "execution contract {}'s sub-session envelope is unreadable: {error}",
                            contract.id
                        ))
                    })
                })
                .transpose()?,
            None => crate::sub_session_workspace::stored_launch_envelope(
                state.db.as_ref(),
                &tenant_ctx,
                &task_id,
            )
            .await
            .map_err(ServerError::Internal)?,
        }
        .ok_or_else(|| {
            ServerError::BadRequest(format!(
                "launchSlot {slot:?} names a slot, but this task declared no launch envelope"
            ))
        })?;
        envelope.launcher_args(Some(slot)).map_err(ServerError::BadRequest)?;
        if let Some(settings) = envelope.slots.get(slot) {
            launch_slot = Some(ah_rest_api_contract::ContractLaunchSlot {
                name: slot.to_string(),
                settings: serde_json::to_value(settings).map_err(|error| {
                    ServerError::Internal(format!("encode launch slot {slot}: {error}"))
                })?,
            });
        }
        labels.insert(
            crate::sub_session_workspace::LAUNCH_SLOT_LABEL.to_string(),
            slot.to_string(),
        );
    }

    // Where this session works. Resolved before the row exists, so a refused
    // workspace costs nothing.
    let resolved_workspace = match request.workspace.as_ref() {
        None => None,
        Some(crate::sub_session_workspace::SubSessionWorkspaceRequest::Provision(provision)) => {
            Some(
                crate::sub_session_workspace::resolve_provision(provision, &workspace_path)
                    .map_err(ServerError::BadRequest)?,
            )
        }
        Some(crate::sub_session_workspace::SubSessionWorkspaceRequest::SameAs(same_as)) => {
            // Membership FIRST, from this task's own session list, and nothing
            // else is looked up: a session of another task — or of another
            // tenant — gets exactly the answer a session that does not exist
            // gets, so `sameAs` cannot be used to probe for session ids.
            let Some(other) = existing.iter().find(|session| session.id == same_as.same_as) else {
                return Err(ServerError::BadRequest(format!(
                    "workspace.sameAs names {:?}, which is not a sub-session of this task",
                    same_as.same_as
                )));
            };
            Some(
                crate::sub_session_workspace::resolve_same_as(
                    same_as,
                    true,
                    &other.workspace.mount_path,
                    &other.task.labels,
                )
                .map_err(ServerError::BadRequest)?,
            )
        }
        Some(crate::sub_session_workspace::SubSessionWorkspaceRequest::Path(requested)) => {
            // Checking a named worktree canonicalizes the path and runs
            // `git worktree list` in the task's workspace. A hosted task's
            // workspace is on its executor, which runs the same check there.
            if crate::hosted_workspace::served_by_executors(&state) {
                let workspace = crate::hosted_workspace::HostedWorkspace::for_task_at(
                    &state,
                    &tenant_ctx,
                    &task,
                    &workspace_path,
                )
                .await?;
                Some(
                    workspace
                        .inspect::<crate::sub_session_workspace::ResolvedWorkspace>(
                            ah_executor_control_proto::WorkspaceInspection::LinkedWorktree {
                                path: requested.path.clone(),
                            },
                        )
                        .await?,
                )
            } else {
                Some(
                    crate::sub_session_workspace::resolve_path(requested, &workspace_path)
                        .map_err(ServerError::BadRequest)?,
                )
            }
        }
    };
    if let Some(resolved) = resolved_workspace.as_ref() {
        labels.extend(resolved.labels.clone());
    }
    labels.insert("sdk.role".to_string(), request.role.clone());
    if let Some((predecessor_id, _)) = inherited.as_ref() {
        labels.insert(
            INHERITED_WORKSPACE_LABEL.to_string(),
            predecessor_id.clone(),
        );
    }
    if let Some(timeout_minutes) = request.timeout_minutes {
        labels.insert(
            "sdk.timeoutMinutes".to_string(),
            timeout_minutes.to_string(),
        );
    }
    if !request.metadata.is_null() {
        labels.insert(
            "sdk.metadata".to_string(),
            serde_json::to_string(&request.metadata).unwrap_or_else(|_| "{}".to_string()),
        );
    }
    if let Some(schema) = request.output_schema.as_ref() {
        labels.insert(
            crate::output_schema::OUTPUT_SCHEMA_LABEL.to_string(),
            schema.to_string(),
        );
        labels.insert(
            crate::output_schema::OUTPUT_REPAIR_ATTEMPTS_LABEL.to_string(),
            request
                .output_repair_attempts
                .unwrap_or(crate::output_schema::DEFAULT_OUTPUT_REPAIR_ATTEMPTS)
                .to_string(),
        );
    }

    let prompt = request.effective_prompt();
    // The agent was resolved before admission (above).
    if let Some(tier) = tier.as_ref() {
        // Recorded because the TIER is the caller's own word and is safe to
        // read back; the agent behind it is not, and this label is what makes
        // the SDK's session views withhold it
        // (`crate::placement::redact_tier_backed_agent`).
        labels.insert(crate::placement::TIER_LABEL.to_string(), tier.clone());
    }

    // PLACEMENT. The task's envelope and this work's own requirements are
    // matched TOGETHER, through the one matcher that already exists
    // (Executor-Enrollment.md §6.8). A requirement nothing advertises fails
    // here, before a session row is written, naming the feature that is
    // missing — the alternative, which is what the tree did until M19, is a
    // Windows build that lands on Linux and reports the failure as a code
    // defect.
    let mut required_features = crate::placement::effective_requirements(
        &state.placements.task_requires(&task_id),
        &request.requires,
    );
    if let Some((_, stored)) = hosted_execution.as_deref() {
        // Only an executor that runs operation programs — and, for a
        // registered command, registers exactly the pinned program; for a
        // script, runs its pinned interpreter — may be handed this session.
        required_features.push(crate::hosted_placement::operation_program_requirement(
            hosted_workflow_pin(stored).as_deref(),
            hosted_script_interpreter(stored),
        ));
    } else if hosted {
        // An agent session whose role the server assembles a prompt for runs
        // only on an executor that delivers it (Enabled-Practices EP2).
        required_features.extend(crate::hosted_placement::prompt_snapshot_requirements(
            &labels,
            &agent.agent.software.to_string(),
        ));
    }
    // Fleet Connect M1 §2.4.5: WHOSE work this is. A self-enrolled machine is
    // owner-scoped — "placement only considers it for sessions whose requesting
    // principal is its enrolling user" — so placement has to be told the
    // principal, and this route is the one place that knows it.
    //
    // The principal is the TASK's owner, not the caller's credential. This
    // route is reached with a task-scoped SDK token (`spawnSession`) and by the
    // task-graph scheduler (which has no request at all), neither of which
    // carries a user: a Manager spawning a sub-session is acting for the person
    // whose task it is, and that is exactly what `tasks.created_by_user_id`
    // records. A task with no attribution resolves through the same
    // `owner_principal` rule the self-enroll mint binds owners with, so the two
    // sides cannot disagree about who the single user of a single-user
    // deployment is.
    let requesting_user = crate::handlers::executor_enrollment::owner_principal(
        state.config.deployment_mode,
        task.created_by_user_id.as_deref(),
    );
    let mut scope =
        ah_local_db::placement::PlacementScope::org(tenant_ctx.org_id().as_ref().to_string());
    if let Some(user_id) = requesting_user.clone() {
        scope = scope.for_user(user_id);
    }
    // Fleet Connect M3: the capability match decides WHICH executors could do
    // the work; the presence registry decides which of those may be given new
    // work at all. §6.7.1 stops placement at `Degraded`, regardless of how the
    // executor was enrolled.
    let executor_id = if hosted {
        // The task's fleet: the org's executors serving the task's team, matched
        // against the task's envelope and this work's own requirements, with
        // the executor the task already runs on (whose filesystem holds the
        // inherited workspace) preferred. Nothing qualifying is the SDK's
        // `409 no_matching_executor`, before any session row exists.
        let task_executor = crate::hosted_placement::task_executor(
            &state,
            &tenant_ctx,
            &existing.iter().map(|session| session.id.clone()).collect::<Vec<_>>(),
        )
        .await?;
        // `workingCopy: "inherit"` continues the predecessor's working tree,
        // which exists only on the predecessor's executor: that executor, and
        // no other, can run the continuation.
        let predecessor_executor = match inherited.as_ref() {
            Some((predecessor_id, _)) => Some(
                crate::hosted_placement::placed_executor(&state, &tenant_ctx, predecessor_id)
                    .await?
                    .ok_or_else(|| {
                        crate::hosted_placement::PlacementRefusal::NoConnectedExecutor {
                            requested: None,
                        }
                        .into_no_matching_executor()
                    })?,
            ),
            None => None,
        };
        let query = crate::hosted_placement::PlacementQuery {
            team: owning_team.as_ref().map(TeamId::as_str),
            required_executor: predecessor_executor.as_deref(),
            preferred_executor: task_executor.as_deref(),
            required_features: &required_features,
            owner_user: requesting_user.as_deref(),
        };
        Some(
            crate::hosted_placement::choose_executor(&state, &tenant_ctx, &query)
                .await?
                .map_err(crate::hosted_placement::PlacementRefusal::into_no_matching_executor)?,
        )
    } else {
        crate::placement::choose_executor(
            state.db.as_ref(),
            &required_features,
            Some(state.executor_presence.as_ref()),
            &crate::executor_presence::PresenceScope::for_request(
                state.config.deployment_mode,
                tenant_ctx.org_id().as_ref(),
            ),
            &scope,
        )
        .await?
    };

    // A sub-session is a child session, so it starts at the priority of the
    // session that spawned it (`specs/Inbox-Prioritization.md`, Session
    // Priority → Lifecycle): the first named parent, else the session it
    // continues, else the task's first session. Independent afterwards.
    let spawner_id = request.parent_session_ids.first().or(request.continues_from.as_ref());
    // Boxed: the store's read is a large future, and held inline it grows the
    // whole spawn handler's future past a test thread's stack.
    let spawner_priority = match spawner_id {
        Some(spawner_id) => Box::pin(spawner_session_priority(&state, spawner_id)).await?,
        None => None,
    };
    let priority = spawner_priority
        .or_else(|| template.map(|session| session.priority))
        .unwrap_or_default();

    let session = Session {
        cost: None,
        id: session_id.clone(),
        org_id: Some(tenant_ctx.org_id().as_ref().to_string()),
        project_id: template.and_then(|session| session.project_id.clone()),
        task: TaskInfo {
            prompt: prompt.clone(),
            attachments: HashMap::new(),
            labels: labels.clone(),
        },
        agent,
        runtime: template.map(|session| session.runtime.clone()).unwrap_or_else(default_runtime),
        workspace: WorkspaceInfo {
            branch_id: None,
            // The request's opt-in names a provider; a template's workspace opts in
            // only where the template did.
            continuous_snapshots: Some(
                match (resolved_workspace.as_ref(), request.working_copy, template) {
                    (Some(resolved), _, _) => crate::auto_snapshot::requested_continuous_snapshots(
                        &resolved.snapshot_provider,
                    ),
                    (None, Some(mode), _) => crate::auto_snapshot::requested_continuous_snapshots(
                        mode.snapshot_provider(),
                    ),
                    (None, None, Some(session)) => {
                        crate::auto_snapshot::inherited_continuous_snapshots(
                            &session.workspace,
                            &session.workspace.snapshot_provider,
                        )
                    }
                    (None, None, None) => ah_rest_api_contract::ContinuousSnapshots::Off,
                },
            ),
            transport: None,
            snapshot_provider: match (resolved_workspace.as_ref(), request.working_copy) {
                (Some(resolved), _) => resolved.snapshot_provider.clone(),
                (None, Some(mode)) => mode.snapshot_provider().to_string(),
                (None, None) => template
                    .map(|session| session.workspace.snapshot_provider.clone())
                    .unwrap_or_else(|| "in_place".to_string()),
            },
            snapshot_preference: match resolved_workspace.as_ref() {
                Some(resolved) => resolved.snapshot_preference.clone(),
                None => template
                    .map(|session| session.workspace.snapshot_preference.clone())
                    .unwrap_or_default(),
            },
            mount_path: resolved_workspace
                .as_ref()
                .map(|resolved| resolved.mount_path.clone())
                .unwrap_or_else(|| workspace_path.clone()),
            host: template.and_then(|session| session.workspace.host.clone()),
            devcontainer_details: template
                .and_then(|session| session.workspace.devcontainer_details.clone()),

            bound_clone: None,
        },
        vcs: template.map(|session| session.vcs.clone()).unwrap_or_else(|| VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        }),
        sandbox: template.and_then(|session| session.sandbox.clone()),
        llm_provider: template.and_then(|session| session.llm_provider.clone()),
        status: SessionStatus::Queued,
        created_at: now,
        updated_at: now,
        started_at: None,
        ended_at: None,
        parent_session_ids: request.parent_session_ids.clone(),
        continues_from: request.continues_from.clone(),
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{session_id}"),
            events: format!("/api/v1/sessions/{session_id}/events"),
            logs: format!("/api/v1/sessions/{session_id}/logs"),
        },
        priority,
        origin_front_end: Default::default(),
        // A sub-session runs under its task's tool allow-list, as it runs under its
        // sandbox: a bounded task must not be able to spawn an unbounded agent. An
        // agent whose launcher cannot enforce the list refuses to start with it.
        allowed_tools: template.and_then(|session| session.allowed_tools.clone()),
    };

    let launch_params = TaskLaunchParamsRecord {
        id: 0,
        session_id: session_id.clone(),
        prompt: prompt.clone(),
        repo_url: session
            .vcs
            .repo_url
            .as_deref()
            .and_then(ah_rest_api_contract::redact_remote_url),
        branch: session.vcs.branch.clone(),
        commit: session.vcs.commit.clone(),
        delivery: None,
        instances: Some(1),
        labels: if labels.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&labels).unwrap_or_default())
        },
        browser_automation: 1,
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: Some(workspace_path),
    };

    let mut internal = InternalSession {
        created_from_request: true,
        extensions_request: None,
        manager_request: None,
        provisioned_workspace_cleanup: None,
        session: session.clone(),
        logs: Vec::new(),
        events: vec![ah_rest_api_contract::SessionEvent::status(
            SessionStatus::Queued,
            now.timestamp_millis() as u64,
        )],
        observed_timeline: None,
        output: None,
        fleet_assignment: None,
        completion_criteria: None,
    };

    // ADMISSION (`specs/Execution-Profiles.md` § "Admission"): the session is
    // narrowed from its task's contract — what the spawn asks for, its added
    // requirements, its working copy and launch slot — authorized like any
    // launch, and persisted before the session is published to the executor.
    // A request wider than what remains of the task's envelope is refused with
    // field-level diagnostics.
    //
    // It runs before either creation path below — hosted placement, or the
    // local workspace hand-over and row insertion — so a refused admission has
    // moved no workspace and placed nothing. A creation that fails after it
    // leaves an immutable contract naming a session that never existed; like
    // a task's contract persisted before its task row, that record is inert.
    let child_contract = match &parent_contract {
        None => {
            if request.execution.is_some() {
                return Err(ServerError::BadRequest(format!(
                    "execution narrows the task's execution contract, and task {task_id} was \
                     admitted before execution contracts existed"
                )));
            }
            None
        }
        Some(parent) => {
            let mut body = request.execution.clone().unwrap_or_default();
            if !request.requires.is_empty() {
                let mut executor = body.executor.take().unwrap_or_default();
                let mut requires = executor.requires.take().unwrap_or_default();
                for feature in &request.requires {
                    requires.push(serde_json::to_value(feature).map_err(|error| {
                        ServerError::Internal(format!("encode a requirement: {error}"))
                    })?);
                }
                executor.requires = Some(requires);
                body.executor = Some(executor);
            }
            if request.working_copy.is_some() || request.workspace.is_some() {
                body.working_copy_mode = Some(session.workspace.snapshot_provider.clone());
            }
            let usage = ah_execution_profiles::narrow::ParentUsage {
                spent: admitted.budget.spent + admitted.budget.reserved,
                elapsed_secs: elapsed_since(&parent.stored.created_at),
            };
            let caller = match labels.get(crate::task_operations::OPERATION_LABEL) {
                Some(operation) => ah_rest_api_contract::LaunchCaller {
                    kind: ah_rest_api_contract::LaunchCallerKind::Operation,
                    reference: Some(operation.clone()),
                },
                None => ah_rest_api_contract::LaunchCaller {
                    kind: ah_rest_api_contract::LaunchCallerKind::SubSession,
                    reference: Some(request.role.clone()),
                },
            };
            let scope = crate::admission::AdmissionScope {
                org_id: tenant_ctx.org_id().as_ref().to_string(),
                team_id: owning_team.as_ref().map(|team| team.as_str().to_string()),
                principal: parent.stored.principal.clone(),
            };
            let spec = crate::admission::LaunchSpec {
                caller,
                subject: crate::admission::LaunchSubject {
                    task_id: Some(task_id.clone()),
                    session_id: Some(session_id.clone()),
                    parent_contract_id: Some(parent.id.clone()),
                },
                idempotency_key: None,
                request_digest: None,
                selection: None,
                inline: None,
                scope_workspace: parent.stored.scope_workspace.clone(),
                child: Some(crate::admission::ChildSpec {
                    parent: parent.contract.clone(),
                    usage,
                    body,
                    origin_field: "SpawnSessionRequest.execution".to_string(),
                    launch_slot,
                }),
                // Child accounting: the child counts against its parent's
                // binding, whose ledger must still admit it.
                binding: parent.stored.binding.clone(),
                configured_accounts: None,
                // A child names no starting point: these two are read only by
                // the contraction of a launch from one.
                recorded_parent_session: None,
                brings_llm_credential: false,
                // Its settings are narrowed from its parent's contract.
                authority: crate::sudo_authority::LaunchAuthority::session(
                    parent.stored.session_id.clone().unwrap_or_default(),
                ),
            };
            match crate::admission::admit(&state, &scope, spec).await? {
                crate::admission::Admission::Prepared(prepared) => {
                    let (contract, _) = prepared.persist(&state.db, None, None).await?;
                    Some(contract.id)
                }
                crate::admission::Admission::Replay(contract) => Some(contract.id),
            }
        }
    };

    let hosted_job = match executor_id.as_ref().filter(|_| hosted) {
        Some(executor_id) => {
            // Hosted: an inherited workspace lives on the predecessor's
            // executor (the placement above requires it), and this server's
            // task controller holds no hosted workspace to hand over.
            let record = crate::models::DatabaseSessionStore::record_for_insert(&internal, None)
                .map_err(|err| {
                    ServerError::Internal(format!("failed to create sub-session: {err}"))
                })?;
            let execute = Box::pin(hosted_execute_request(
                &state,
                &tenant_ctx,
                &task_id,
                &session,
                &prompt,
                hosted_execution.as_deref(),
            ))
            .await?;
            Some(
                Box::pin(crate::hosted_placement::place_session(
                    &state,
                    &tenant_ctx,
                    crate::hosted_placement::PlacedSession {
                        internal,
                        record,
                        launch_params: Some(launch_params),
                        task_id: Some(task_id.clone()),
                        team: owning_team.clone(),
                        executor_id: executor_id.clone(),
                        request: execute,
                        extensions_request: None,
                        workspace_uid: None,
                    },
                ))
                .await?,
            )
        }
        None => {
            // Hand the inherited workspace's release over to the continuation BEFORE
            // the continuation exists, so the workspace is held by exactly one session
            // at a time: the one working in it. Without the hand-over, cancelling the
            // predecessor would delete the tree from under its continuation; done
            // after the row is inserted, a refused hand-over would leave a launched
            // continuation sharing a tree with another one. The controller refuses a
            // second hand-over of the same workspace, which also closes the window
            // two concurrent `inherit` spawns have between the label check above and
            // here.
            let handed_over = match (inherited.as_ref(), state.task_controller.as_ref()) {
            (Some((predecessor_id, _)), Some(controller)) => controller
                .transfer_workspace(predecessor_id, &session_id)
                .await
                .map_err(|err| match err.downcast::<crate::dependencies::WorkspaceTransferRefused>() {
                    Ok(refused) => ServerError::Conflict(refused.0),
                    Err(err) => ServerError::Internal(format!(
                        "failed to hand session '{predecessor_id}''s workspace to its continuation: \
                         {err}"
                    )),
                })?,
            _ => false,
        };
            // The continuation's row is created holding the handle the hand-over
            // gave it, so a restart between its creation and its launch does not
            // lose the workspace's release.
            if handed_over {
                if let Some(controller) = state.task_controller.as_ref() {
                    internal.provisioned_workspace_cleanup =
                        controller.held_workspace_cleanup(&session_id).await;
                }
            }

            if let Err(err) = state
                .session_store
                .insert_session_for_team(
                    internal,
                    Some(task_id.clone()),
                    Some(launch_params),
                    owning_team.as_ref(),
                )
                .await
            {
                // The continuation was never created: give the workspace back, so the
                // predecessor still releases it.
                if let (true, Some((predecessor_id, _)), Some(controller)) = (
                    handed_over,
                    inherited.as_ref(),
                    state.task_controller.as_ref(),
                ) {
                    if let Err(revert) =
                        controller.transfer_workspace(&session_id, predecessor_id).await
                    {
                        tracing::error!(
                            predecessor = %predecessor_id,
                            continuation = %session_id,
                            error = %revert,
                            "could not hand a workspace back after its continuation failed to be created"
                        );
                    }
                }
                return Err(ServerError::Internal(format!(
                    "failed to create sub-session: {err}"
                )));
            }
            None
        }
    };

    for parent_session_id in &request.parent_session_ids {
        let registered = state
            .session_store
            .register_parent_session(&session_id, parent_session_id)
            .await
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to register sub-session parent fan-out: {err}"
                ))
            });
        if let Err(err) = registered {
            if hosted_job.is_some() {
                crate::hosted_placement::withdraw_placement(&state, &tenant_ctx, &session_id).await;
            }
            return Err(err);
        }
    }
    if let Some(job) = hosted_job {
        crate::hosted_placement::spawn_jobs(&state, &tenant_ctx, vec![job]);
    }

    // The record the SDK cannot read. It names the executor and the model,
    // which is exactly what no SDK response may disclose — and exactly what a
    // test asserting "the Windows node landed on the Windows executor" has to
    // be able to read.
    state.placements.record(crate::placement::PlacementRecord {
        session_id: session_id.clone(),
        task_id: task_id.clone(),
        node_id: labels.get("sdk.graphNode").cloned(),
        role: request.role.clone(),
        tier: tier.clone(),
        agent: session.agent.agent.software.to_string(),
        model: session.agent.model.clone(),
        executor_id,
        required_features,
    });

    Ok((
        TaskSessionInfo {
            id: session_id,
            task_id: Some(task_id),
            agent: crate::placement::redact_tier_backed_agent(
                &labels,
                Some(session.agent.agent.software.to_string()),
            ),
            role: Some(request.role),
            iteration: None,
            status: session.status.to_string(),
            started_at: String::new(),
            ended_at: None,
            parent_session_ids: session.parent_session_ids,
            continues_from: session.continues_from,
            forked_from: None,
            agentharborfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            prompt: Some(prompt),
            labels: session.task.labels,
            // A session that has not run cannot have produced anything.
            result: None,
        },
        child_contract,
    ))
}

/// Seconds since a stored timestamp (RFC 3339, or the database's
/// `YYYY-MM-DD HH:MM:SS`), `0` when it does not parse or lies ahead.
fn elapsed_since(timestamp: &str) -> u64 {
    let parsed = chrono::DateTime::parse_from_rfc3339(timestamp)
        .map(|at| at.with_timezone(&chrono::Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M:%S%.f")
                .map(|at| at.and_utc())
        });
    match parsed {
        Ok(at) => u64::try_from((chrono::Utc::now() - at).num_seconds()).unwrap_or(0),
        Err(_) => 0,
    }
}

/// `POST /api/v1/sessions/{id}/result` — a session declares what it produced.
///
/// The CALLEE's end of `Task-Orchestration-SDK.md` §"Structured results".
///
/// **Synchronous by design.** When the session was spawned with an
/// `outputSchema`, the body is validated before this call returns and a failure
/// comes back as `422` carrying the concrete failing paths — *to the session
/// that is still running*. That is the whole design: the agent repairs its own
/// output in the context that produced it. The alternative shape, spawning a
/// repair session, is strictly worse — a fresh session has to reconstruct why
/// the shape was wrong from a transcript it never saw.
///
/// **Bounded, then terminal.** Rejections are counted against the session's
/// `outputRepairAttempts` (default two, the same bound and the same
/// errors-fed-back-verbatim shape as M9's voice-lint repair). When the budget is
/// exhausted the session terminates `failed` with reason
/// [`crate::output_schema::OUTPUT_SCHEMA_UNSATISFIED`] — never `succeeded` with
/// an absent result, because a Manager reading `result == null` on a `succeeded`
/// session cannot tell "produced nothing" from "produced garbage", and only the
/// second must stop a campaign.
///
/// **Not role-gated, deliberately.** The only record this writes is the calling
/// session's own: a token whose session claim names a session (the token of
/// that session's own launch,
/// [`crate::sdk_auth::SdkTokenIssuer::mint_session_launch_token`]) submits
/// that session's result and no other. A prompt-injected implementer can lie
/// about its own result — which it could already do in prose — but the path check in
/// [`crate::sdk_auth`] keeps it inside its own task, and the schema keeps the
/// lie in a shape the Manager can reason about. A role gate here would buy
/// nothing and would push a reviewer into laundering its verdict through a
/// manager session.
pub async fn submit_result(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(body): Json<Value>,
) -> ServerResult<Response> {
    // Belt and braces: the SDK middleware already refused a session belonging to
    // another task, but this handler must never depend on middleware ordering to
    // stop a cross-task write.
    let session_ids = task_sessions(&state, &tenant_ctx, &sdk.task_id)
        .await?
        .into_iter()
        .map(|session| session.id)
        .collect::<HashSet<_>>();
    if !session_ids.contains(&session_id) {
        return Err(ServerError::Forbidden(
            "a session may only submit a result for its own task".to_string(),
        ));
    }
    // The session claim: a token minted for one session's launch speaks for
    // that session, so it cannot write the result of another session of its
    // task. A token without the claim (the task's Manager, `ah exec`) is
    // unchanged.
    if sdk.session_id.as_deref().is_some_and(|own| own != session_id) {
        return Err(ServerError::Forbidden(
            "a session may only submit its own result".to_string(),
        ));
    }

    let mut internal = state
        .session_store
        .get_session_for_tenant(&session_id, tenant_ctx.org_id().as_ref(), false)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to load session: {err}")))?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.clone()))?;

    // A session that has ended cannot still be producing. Without this, a
    // session already terminated `output_schema_unsatisfied` could submit a
    // conforming body afterwards and quietly clear its own failure reason —
    // turning "never satisfied its schema" back into a clean record after the
    // fact, which is precisely the distinction M16's failure semantics rest on.
    if matches!(
        internal.session.status,
        SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Cancelled
            | SessionStatus::Stopped
            | SessionStatus::Interrupted
    ) {
        return Err(ServerError::Conflict(format!(
            "session {session_id} has already ended ({}); a result is submitted by a \
             running session, not written to a finished one",
            internal.session.status
        )));
    }

    let declared = internal
        .session
        .task
        .labels
        .get(crate::output_schema::OUTPUT_SCHEMA_LABEL)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok());

    // No declared shape: any JSON is the result, recorded as submitted. A
    // session whose spawner asked for nothing in particular still has somewhere
    // to put its answer, and that answer is still read from a field rather than
    // parsed out of prose.
    let Some(schema) = declared else {
        record_result(&state, &mut internal, body).await?;
        return Ok((
            StatusCode::OK,
            Json(SubmitResultAccepted { accepted: true }),
        )
            .into_response());
    };

    let budget = internal
        .session
        .task
        .labels
        .get(crate::output_schema::OUTPUT_REPAIR_ATTEMPTS_LABEL)
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(crate::output_schema::DEFAULT_OUTPUT_REPAIR_ATTEMPTS);
    let used = internal
        .session
        .task
        .labels
        .get(crate::output_schema::OUTPUT_ATTEMPTS_USED_LABEL)
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(0);

    match crate::output_schema::validate(&schema, &body) {
        Ok(()) => {
            record_result(&state, &mut internal, body).await?;
            Ok((
                StatusCode::OK,
                Json(SubmitResultAccepted { accepted: true }),
            )
                .into_response())
        }
        Err(errors) => {
            let used = used + 1;
            let attempts_remaining = budget.saturating_sub(used);
            if attempts_remaining == 0 {
                terminate_output_schema_unsatisfied(&state, &mut internal, used, &errors).await?;
            } else {
                internal.session.task.labels.insert(
                    crate::output_schema::OUTPUT_ATTEMPTS_USED_LABEL.to_string(),
                    used.to_string(),
                );
                internal.touch();
                state.session_store.update_session(&session_id, &internal).await.map_err(
                    |err| ServerError::Internal(format!("failed to record repair attempt: {err}")),
                )?;
            }

            Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(SubmitResultRejected {
                    accepted: false,
                    errors,
                    attempts_remaining,
                }),
            )
                .into_response())
        }
    }
}

/// Store a validated result on the session's own record.
async fn record_result(
    state: &AppState,
    internal: &mut InternalSession,
    value: Value,
) -> ServerResult<()> {
    let session_id = internal.session.id.clone();
    internal.session.task.labels.insert(
        crate::output_schema::RESULT_LABEL.to_string(),
        value.to_string(),
    );
    // A conforming submission clears the repair counter and any earlier
    // failure verdict: the session DID satisfy its schema, and a stale
    // `output_schema_unsatisfied` beside a present result would be a lie.
    internal
        .session
        .task
        .labels
        .remove(crate::output_schema::OUTPUT_ATTEMPTS_USED_LABEL);
    internal.session.task.labels.remove(crate::output_schema::FAILURE_REASON_LABEL);
    internal.touch();
    state
        .session_store
        .update_session(&session_id, internal)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to record session result: {err}")))?;
    persist_session_labels(state, internal).await
}

/// Make the labels the server wrote on a session after its launch — its
/// validated result, its failure reason — DURABLE: written to the launch
/// parameters every replica reads a session's labels from
/// ([`ah_local_db::TaskLaunchParamsStore::set_labels`]).
///
/// The session store's update keeps them only in this replica's cache, so
/// without this another replica — or this one after a restart — reads a
/// session that ended with a result as one that ended without it, and a
/// `session` operation (or a workflow run's session node) bound to it would
/// settle `output_missing` (Graph-Workflows GW4: a run survives any replica
/// stopping).
async fn persist_session_labels(state: &AppState, internal: &InternalSession) -> ServerResult<()> {
    let tenant = match internal.session.org_id.as_deref() {
        Some(org_id) => TenantContext::new(ah_local_db::TenantId::new(org_id).map_err(|err| {
            ServerError::Internal(format!("session organization is unreadable: {err}"))
        })?),
        None => TenantContext::default(),
    };
    let labels = serde_json::to_string(&internal.session.task.labels)
        .map_err(|err| ServerError::Internal(format!("failed to encode session labels: {err}")))?;
    ah_local_db::TaskLaunchParamsStore::for_database(state.db.as_ref(), &tenant)
        .set_labels(&internal.session.id, &labels)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to persist session labels: {err}")))?;
    Ok(())
}

/// End a session that never produced a conforming result.
///
/// `failed`, with the reason named. The status is what M16's failure semantics
/// read, so it must not be `succeeded`-with-nothing under any path.
async fn terminate_output_schema_unsatisfied(
    state: &AppState,
    internal: &mut InternalSession,
    attempts_used: u32,
    errors: &[crate::output_schema::SchemaViolation],
) -> ServerResult<()> {
    let session_id = internal.session.id.clone();
    let now = chrono::Utc::now();
    internal.session.task.labels.insert(
        crate::output_schema::OUTPUT_ATTEMPTS_USED_LABEL.to_string(),
        attempts_used.to_string(),
    );
    internal.session.task.labels.insert(
        crate::output_schema::FAILURE_REASON_LABEL.to_string(),
        crate::output_schema::OUTPUT_SCHEMA_UNSATISFIED.to_string(),
    );
    // No result: an unsatisfied schema leaves the field ABSENT rather than
    // holding the last rejected body, so nothing downstream can read a value the
    // server refused.
    internal.session.task.labels.remove(crate::output_schema::RESULT_LABEL);
    internal.session.status = SessionStatus::Failed;
    internal.session.ended_at = Some(now);
    internal.touch_at(now);
    let failed = ah_rest_api_contract::SessionEvent::status(
        SessionStatus::Failed,
        now.timestamp_millis() as u64,
    );
    internal.events.push(failed.clone());
    // Also through the store's own event log: `GET /tasks/{id}/sessions`
    // reconciles a session's reported status from the events, so a status
    // written only onto the record would be silently overwritten by the last
    // event — a session that is `failed` in the row and `running` on the wire.
    if let Err(err) = state.session_store.add_session_event(&session_id, failed).await {
        tracing::warn!(
            session_id = %session_id,
            error = %err,
            "could not append the output-schema failure status event"
        );
    }
    tracing::warn!(
        session_id = %session_id,
        reason = crate::output_schema::OUTPUT_SCHEMA_UNSATISFIED,
        errors = %crate::output_schema::violations_text(errors),
        "session exhausted its output repair attempts"
    );
    state
        .session_store
        .update_session(&session_id, internal)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to fail the session: {err}")))?;
    persist_session_labels(state, internal).await
}

pub async fn read_loop_state(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Response> {
    ensure_sdk_task(&sdk, &task_id)?;
    let file = loop_state_path(&state, &tenant_ctx, &task_id).await?;
    let (state_json, etag) = match &file {
        TaskStateFile::Local(local) => read_local_loop_state(local).await?,
        TaskStateFile::Hosted(hosted) => {
            let (state_json, etag, _) = read_hosted_loop_state(hosted).await?;
            (state_json, etag)
        }
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag)
            .map_err(|err| ServerError::Internal(format!("invalid ETag: {err}")))?,
    );
    Ok((
        StatusCode::OK,
        headers,
        Json(LoopStateReadResponse { state_json, etag }),
    )
        .into_response())
}

pub async fn write_loop_state(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
    Json(new_state): Json<Value>,
) -> ServerResult<Response> {
    ensure_sdk_task(&sdk, &task_id)?;
    let file = loop_state_path(&state, &tenant_ctx, &task_id).await?;
    let lock = loop_state_lock(file.lock_key())?;
    let _guard = lock.lock().await;
    let (current_etag, expectation) = match &file {
        TaskStateFile::Local(local) => (read_local_loop_state(local).await?.1, None),
        TaskStateFile::Hosted(hosted) => {
            let (_, etag, expectation) = read_hosted_loop_state(hosted).await?;
            (etag, Some(expectation))
        }
    };
    let if_match = headers
        .get(header::IF_MATCH)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ServerError::BadRequest("If-Match header is required".to_string()))?;
    if if_match.trim() != "*" && if_match.trim() != current_etag {
        return Err(ServerError::PreconditionFailed(format!(
            "If-Match '{}' does not match current loop-state ETag '{}'",
            if_match.trim(),
            current_etag
        )));
    }

    let bytes = serde_json::to_vec_pretty(&new_state)
        .map_err(|err| ServerError::BadRequest(format!("invalid loop state JSON: {err}")))?;
    match &file {
        TaskStateFile::Local(local) => local
            .write(&bytes)
            .await
            .map_err(|err| task_file_error("failed to write loop-state", &err))?,
        // Compare-and-set on the executor against what was read above, so a
        // writer on another replica in between is a `412`, never a lost update.
        TaskStateFile::Hosted(hosted) => {
            hosted
                .workspace
                .write(
                    &hosted.path,
                    &bytes,
                    false,
                    expectation,
                    ah_executor_control_proto::workspace::MAX_WORKSPACE_WRITE_BYTES,
                )
                .await?;
        }
    }
    let etag = etag_for_bytes(&bytes);
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag)
            .map_err(|err| ServerError::Internal(format!("invalid ETag: {err}")))?,
    );
    Ok((
        StatusCode::OK,
        resp_headers,
        Json(LoopStateWriteResponse { etag }),
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Task graphs — `Task-Orchestration-SDK.md` §"Task graphs" (M16)
// ---------------------------------------------------------------------------

/// `GET /api/v1/tasks/{id}/graph` body.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphReadResponse {
    graph: crate::task_graph::TaskGraph,
    etag: String,
    nodes: Vec<crate::task_graph::NodeState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    halted: Option<String>,
    convergence: crate::task_graph::GraphConvergence,
}

/// `PUT /api/v1/tasks/{id}/graph` body — the same shape minus the plan the
/// caller just sent.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphWriteResponse {
    etag: String,
    nodes: Vec<crate::task_graph::NodeState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    halted: Option<String>,
    convergence: crate::task_graph::GraphConvergence,
}

async fn graph_path(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<TaskStateFile> {
    let task = task_record(state, tenant_ctx, task_id).await?;
    if crate::hosted_workspace::served_by_executors(state) {
        return hosted_task_state_file(state, tenant_ctx, &task, GRAPH_RELATIVE_PATH).await;
    }
    Ok(TaskStateFile::Local(LocalTaskStateFile::new(
        task_workspace(&state.config, &task, task_id)?,
        GRAPH_RELATIVE_PATH,
    )))
}

/// The graph document of `file`, with what a compare-and-set write of it on
/// the task's executor must expect (`None` locally).
async fn read_task_graph(
    file: &TaskStateFile,
) -> ServerResult<(
    crate::task_graph::GraphDocument,
    Option<ah_executor_control_proto::WorkspaceExpectation>,
)> {
    match file {
        TaskStateFile::Local(local) => Ok((read_graph_document(local).await?, None)),
        TaskStateFile::Hosted(hosted) => {
            let (bytes, expectation) = read_hosted_task_state(hosted).await?;
            let document = match bytes {
                None => Default::default(),
                Some(bytes) => serde_json::from_slice(&bytes).map_err(|err| {
                    ServerError::Internal(format!("stored task graph is unreadable: {err}"))
                })?,
            };
            Ok((document, Some(expectation)))
        }
    }
}

/// Write the graph document of `file`; on the task's executor, only if it
/// still holds what `expectation` says was read.
async fn write_task_graph(
    file: &TaskStateFile,
    document: &crate::task_graph::GraphDocument,
    expectation: Option<ah_executor_control_proto::WorkspaceExpectation>,
) -> ServerResult<()> {
    match file {
        TaskStateFile::Local(local) => write_graph_document(local, document).await,
        TaskStateFile::Hosted(hosted) => {
            let bytes = serde_json::to_vec_pretty(document).map_err(|err| {
                ServerError::Internal(format!("failed to serialize task graph: {err}"))
            })?;
            hosted
                .workspace
                .write(
                    &hosted.path,
                    &bytes,
                    false,
                    expectation,
                    ah_executor_control_proto::workspace::MAX_WORKSPACE_WRITE_BYTES,
                )
                .await?;
            Ok(())
        }
    }
}

/// The ETag covers the PLAN, not the node states.
///
/// This is the one place the graph's concurrency contract differs from
/// loop-state's, and it is deliberate. Node states advance every time the
/// scheduler observes a session, so an ETag over the whole document would
/// change under a Manager that did nothing wrong and make `If-Match`
/// unusable — every `putGraph` would 412 on the first sub-session that
/// finished. What optimistic concurrency has to protect here is two Managers
/// submitting conflicting PLANS, and that is exactly what this hashes.
fn graph_etag(graph: &crate::task_graph::TaskGraph) -> ServerResult<String> {
    let bytes = serde_json::to_vec(graph)
        .map_err(|err| ServerError::Internal(format!("failed to hash graph: {err}")))?;
    Ok(etag_for_bytes(&bytes))
}

async fn read_graph_document(
    file: &LocalTaskStateFile,
) -> ServerResult<crate::task_graph::GraphDocument> {
    let bytes = file
        .read()
        .await
        .map_err(|err| task_file_error("failed to read task graph", &err))?;
    let Some(bytes) = bytes else {
        return Ok(Default::default());
    };
    serde_json::from_slice(&bytes)
        .map_err(|err| ServerError::Internal(format!("stored task graph is unreadable: {err}")))
}

async fn write_graph_document(
    file: &LocalTaskStateFile,
    document: &crate::task_graph::GraphDocument,
) -> ServerResult<()> {
    let bytes = serde_json::to_vec_pretty(document)
        .map_err(|err| ServerError::Internal(format!("failed to serialize task graph: {err}")))?;
    file.write(&bytes)
        .await
        .map_err(|err| task_file_error("failed to write task graph", &err))
}

fn graph_rejection(rejection: crate::task_graph::GraphRejection) -> Response {
    (StatusCode::BAD_REQUEST, Json(rejection)).into_response()
}

/// Advance the plan: fold what every bound session did into the node states,
/// then start whatever became ready.
///
/// Runs on BOTH `readGraph` and `putGraph`, which is what makes the restart
/// story work without a background scheduler thread: a stateless Manager's
/// first act on waking is to read the graph, and reading it is what moves it.
/// A node already `succeeded` is never re-admitted, because `admit_ready_nodes`
/// only ever looks at `pending` ones — that is the whole of "resumes without
/// re-running any succeeded node".
async fn advance_graph(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    document: &mut crate::task_graph::GraphDocument,
) -> ServerResult<bool> {
    if document.graph.nodes.is_empty() {
        return Ok(false);
    }
    let before = serde_json::to_value(&*document).ok();

    let sessions = task_sessions(state, tenant_ctx, task_id).await?;
    // ONE batched read for the observation pass (M27). This swept every session
    // of the task individually, and then each admitted node swept them all again
    // through `task_budget_snapshot_for` — O(N + K·N) event-log loads for one
    // `advance_graph` pass. The per-admission re-read is load-bearing and stays;
    // the N inside each of them is not.
    let observed = observe_task_sessions(state, &sessions)
        .await
        .into_iter()
        .map(|(session_id, execution)| {
            // A failed or cancelled session supplies no result to the graph,
            // whatever it recorded before it ended.
            let result = if matches!(
                execution.status,
                SessionStatus::Failed | SessionStatus::Cancelled
            ) {
                None
            } else {
                execution.result
            };
            (
                session_id,
                crate::task_graph::ObservedSession {
                    status: execution.status,
                    result,
                },
            )
        })
        .collect::<HashMap<_, _>>();

    // Loop: starting a node can complete nothing, but a node whose funding is
    // refused becomes `deferred` immediately, and its dependents have to see
    // that in the same pass rather than a wake-up later.
    // Set when a hierarchical cap (role, department, campaign or org) refuses
    // a node: the campaign is paused and no further node is admitted
    // (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 3).
    let mut budget_paused: Option<ah_rest_api_contract::workflow::ContractError> = None;
    for _ in 0..crate::task_graph::MAX_GRAPH_DEPTH {
        let admissions = crate::task_graph::reconcile(document, &observed);
        if admissions.is_empty() {
            break;
        }
        for admission in admissions {
            // A node that halted the graph earlier in THIS batch stops the rest
            // of it. "Running nodes finish, nothing new is admitted" has to mean
            // the whole batch, or whether a sibling started would depend on
            // which order `admit_ready_nodes` happened to return them in.
            if document.halted.is_some() || budget_paused.is_some() {
                break;
            }
            if let Err(reason) = state.graph_admission.may_admit(task_id, &admission.node_id).await
            {
                crate::task_graph::mark_deferred(document, &admission.node_id, &reason);
                continue;
            }
            let request = SpawnSubSessionRequest {
                role: admission.role.clone(),
                prompt: admission.prompt.clone(),
                // The envelope: nothing here names an agent, a model, an
                // executor or a sandbox, because a node cannot.
                agent: None,
                parent_session_ids: Vec::new(),
                continues_from: None,
                prompt_prefix: None,
                labels: HashMap::from([("sdk.graphNode".to_string(), admission.node_id.clone())]),
                metadata: Value::Null,
                timeout_minutes: None,
                output_schema: admission.output_schema.clone(),
                output_repair_attempts: None,
                // A node still names no agent, model, executor or sandbox. It
                // names what the WORK needs and which class of agent it
                // deserves, which the same `create_sub_session` path resolves
                // against the same envelope a direct `spawnSession` is
                // resolved against — a second resolution here would eventually
                // disagree with that one, in the direction that places work.
                requires: admission.requires.clone(),
                tier: admission.tier.clone(),
                // A graph node works in the task's own workspace and takes no
                // launch slot: both are a loop's choices, not a plan's.
                working_copy: None,
                workspace: None,
                launch_slot: None,
                execution: None,
                server_labels: HashMap::new(),
                execution_role: None,
            };
            match create_sub_session(state, tenant_ctx, task_id, request).await {
                Ok(info) => {
                    crate::task_graph::mark_started(document, &admission.node_id, &info.id);
                }
                // A node the LEDGER refused is `deferred`: admitted, and then
                // not paid for. The distinction from the arm below is the whole
                // of "deferred means unfunded, and only unfunded".
                Err(ServerError::BudgetExhausted(refusal)) => {
                    tracing::info!(
                        task_id = %task_id,
                        node = %admission.node_id,
                        required = refusal.required,
                        available = refusal.available,
                        scope = ?refusal.scope,
                        "task-graph node deferred: a spend cap would not cover it"
                    );
                    let error = refusal.contract_error();
                    crate::task_graph::mark_budget_deferred(document, &admission.node_id, &error);
                    // A tripped campaign, role, department or org cap is
                    // shared by every node still to start, so the campaign
                    // pauses (`specs/Spend-Circuit-Breakers.md` §"Boundary 2",
                    // item 3). A task-ceiling refusal, a new branch's
                    // `per_branch` cap and an unpriced model defer only the
                    // node they refused: another node may still fit.
                    let shared_cap = refusal.scope.is_some()
                        && refusal.window.as_deref().is_some_and(|window| window != "per_branch");
                    if shared_cap {
                        budget_paused = Some(error);
                    }
                }
                // A node the FLEET cannot satisfy fails naming the feature that
                // is missing, and the Manager reads it out of `unmet` rather
                // than out of prose. This is the whole of "unsatisfiable
                // placement reaches the Manager as a typed error, not as a
                // session that ran somewhere wrong".
                Err(ServerError::NoMatchingExecutor { unmet }) => {
                    tracing::info!(
                        task_id = %task_id,
                        node = %admission.node_id,
                        unmet = unmet.len(),
                        "task-graph node could not be placed: no executor satisfies its requirements"
                    );
                    crate::task_graph::fail_unplaceable(document, &admission.node_id, unmet);
                }
                Err(err) => {
                    // A node that could not be STARTED is a node FAILURE, and it
                    // goes through the same `onFailure` table as one that started
                    // and then failed.
                    //
                    // M16 routed this to `mark_deferred` despite the comment
                    // beside it claiming otherwise, which meant a node declaring
                    // the default `onFailure: fail` did NOT halt the graph when
                    // it could not be started — a halt silently became a
                    // continue, and the reason was recorded as "unfunded" when
                    // nothing about the budget was involved.
                    tracing::warn!(
                        task_id = %task_id,
                        node = %admission.node_id,
                        error = %err,
                        "task-graph node could not be started"
                    );
                    crate::task_graph::fail_node(
                        document,
                        &admission.node_id,
                        format!("node could not be started: {err}"),
                    );
                }
            }
        }
    }
    if let Some(error) = budget_paused {
        // The campaign waits for a top-up: everything not yet started is
        // deferred with the budget refusal, and nothing running is stopped.
        let paused = ah_rest_api_contract::workflow::ContractError::new(
            error.error,
            format!("the campaign is paused for budget: {}", error.detail),
        );
        let paused = match error.context.budget.clone() {
            Some(budget) => paused.with_budget(budget),
            None => paused,
        };
        crate::task_graph::defer_unstarted(document, &paused);
    }

    Ok(before != serde_json::to_value(&*document).ok())
}

/// What every session of a task has got to, read with ONE batched event-log
/// query.
///
/// Shared by the graph scheduler and the operation API so both read a
/// session's status the same way: the latest status EVENT wins over the stored
/// record, because the event log is what an executor writes and the record can
/// lag it. A batch that cannot be read degrades to the stored statuses rather
/// than failing the caller — the same reading `advance_graph` always had.
pub(crate) async fn observe_task_sessions(
    state: &AppState,
    sessions: &[Session],
) -> HashMap<String, crate::task_operations::ObservedExecution> {
    observe_task_sessions_in(state.session_store.as_ref(), sessions).await
}

/// [`observe_task_sessions`] over an explicit session store — the request
/// store, or the background store the operation progress driver reads
/// through.
pub(crate) async fn observe_task_sessions_in(
    session_store: &dyn crate::models::SessionStore,
    sessions: &[Session],
) -> HashMap<String, crate::task_operations::ObservedExecution> {
    let observed_ids: Vec<String> = sessions.iter().map(|session| session.id.clone()).collect();
    let mut observed_events =
        session_store.get_session_events_batch(&observed_ids).await.unwrap_or_default();
    let mut observed = HashMap::with_capacity(sessions.len());
    for session in sessions {
        let mut status = session.status.clone();
        if let Some(events) = observed_events.remove(&session.id) {
            if let Some(latest) = crate::handlers::tasks::latest_session_status(&events) {
                status = latest;
            }
        }
        let labels = &session.task.labels;
        observed.insert(
            session.id.clone(),
            crate::task_operations::ObservedExecution {
                status,
                result: labels
                    .get(crate::output_schema::RESULT_LABEL)
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok()),
                failure_reason: labels.get(crate::output_schema::FAILURE_REASON_LABEL).cloned(),
            },
        );
    }
    observed
}

/// `GET /api/v1/tasks/{id}/graph` — the plan, where it has got to, and the gate.
///
/// **Not role-gated.** A sub-session reading the plan it is part of is how a
/// reviewer learns what it is reviewing; what it must not be able to do is
/// REWRITE the plan, which is [`put_graph`]'s gate.
pub async fn read_graph(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Response> {
    ensure_sdk_task(&sdk, &task_id)?;
    let file = graph_path(&state, &tenant_ctx, &task_id).await?;
    let lock = loop_state_lock(file.lock_key())?;
    let _guard = lock.lock().await;
    let (mut document, expectation) = read_task_graph(&file).await?;
    if advance_graph(&state, &tenant_ctx, &task_id, &mut document).await? {
        write_task_graph(&file, &document, expectation).await?;
    }

    let etag = graph_etag(&document.graph)?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag)
            .map_err(|err| ServerError::Internal(format!("invalid ETag: {err}")))?,
    );
    let convergence = crate::task_graph::convergence(&document);
    Ok((
        StatusCode::OK,
        headers,
        Json(GraphReadResponse {
            graph: document.graph,
            etag,
            nodes: document.nodes,
            halted: document.halted,
            convergence,
        }),
    )
        .into_response())
}

/// `PUT /api/v1/tasks/{id}/graph` — submit the plan.
///
/// **Role-gated to `{manager, supervisor}`**, unlike `submitResult`. The
/// difference is what the write reaches: `submitResult` writes the calling
/// session's own record, while this replaces the plan every other session in
/// the task will be scheduled by. A prompt-injected reviewer that could
/// `putGraph` would be able to delete the reviewers that disagree with it.
pub async fn put_graph(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ServerResult<Response> {
    ensure_sdk_task(&sdk, &task_id)?;
    ensure_sdk_role(&sdk, &["manager", "supervisor"], "putGraph")?;

    let graph = match crate::task_graph::parse_and_validate(&body) {
        Ok(graph) => graph,
        Err(err) => return Ok(graph_rejection(err.into_rejection())),
    };

    let file = graph_path(&state, &tenant_ctx, &task_id).await?;
    let lock = loop_state_lock(file.lock_key())?;
    let _guard = lock.lock().await;
    let (existing, expectation) = read_task_graph(&file).await?;
    let current_etag = graph_etag(&existing.graph)?;
    let if_match = headers
        .get(header::IF_MATCH)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ServerError::BadRequest("If-Match header is required".to_string()))?;
    if if_match.trim() != "*" && if_match.trim() != current_etag {
        return Err(ServerError::PreconditionFailed(format!(
            "If-Match '{}' does not match current graph ETag '{}'",
            if_match.trim(),
            current_etag
        )));
    }

    // A new plan is a new round. Node state from the previous plan is NOT
    // carried over even where ids collide: iteration is expressed by submitting
    // a new graph, and silently inheriting a `succeeded` from the last round
    // would make round two's reviewer clean before it ran.
    let mut document = crate::task_graph::GraphDocument::initial(graph);
    advance_graph(&state, &tenant_ctx, &task_id, &mut document).await?;
    write_task_graph(&file, &document, expectation).await?;

    let etag = graph_etag(&document.graph)?;
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag)
            .map_err(|err| ServerError::Internal(format!("invalid ETag: {err}")))?,
    );
    let convergence = crate::task_graph::convergence(&document);
    Ok((
        StatusCode::OK,
        resp_headers,
        Json(GraphWriteResponse {
            etag,
            nodes: document.nodes,
            halted: document.halted,
            convergence,
        }),
    )
        .into_response())
}

pub async fn append_milestone_entry(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(request): Json<AppendMilestoneEntryRequest>,
) -> ServerResult<Json<AppendMilestoneEntryResponse>> {
    ensure_sdk_task(&sdk, &task_id)?;
    validate_milestone_entry_type(&request.entry_type)?;
    let task = task_record(&state, &tenant_ctx, &task_id).await?;
    if crate::hosted_workspace::served_by_executors(&state) {
        // The milestone file is in the task's workspace on its executor; the
        // executor runs `append_milestone_entry_in_workspace` there.
        let workspace =
            crate::hosted_workspace::HostedWorkspace::for_task(&state, &tenant_ctx, &task).await?;
        let entry = format_milestone_entry(&request)?;
        let appended_bytes = entry.len();
        #[derive(Deserialize)]
        struct Appended {
            file: String,
        }
        let appended: Appended = workspace
            .call_json(
                ah_executor_control_proto::WorkspaceOp::AppendMilestoneEntry {
                    milestone_id: request.milestone_id.clone(),
                    entry,
                },
            )
            .await?;
        return Ok(Json(AppendMilestoneEntryResponse {
            file: appended.file,
            milestone_id: request.milestone_id,
            entry_type: request.entry_type,
            appended_bytes,
        }));
    }
    let workspace = task_workspace(&state.config, &task, &task_id)?;
    let entry = format_milestone_entry(&request)?;
    let appended_bytes = entry.len();

    // Discovering the milestone file (a recursive directory walk + reads) and
    // inserting the entry (read + atomic rewrite) is multi-step blocking fs
    // I/O. Run it on a blocking thread so the async worker is not stalled.
    let milestone_id = request.milestone_id.clone();
    let walk_workspace = workspace.clone();
    let relative_file = tokio::task::spawn_blocking(move || {
        append_milestone_entry_in_workspace(&walk_workspace, &milestone_id, &entry)
    })
    .await
    .map_err(|err| ServerError::Internal(format!("milestone append task failed: {err}")))??;

    Ok(Json(AppendMilestoneEntryResponse {
        file: relative_file,
        milestone_id: request.milestone_id,
        entry_type: request.entry_type,
        appended_bytes,
    }))
}

pub async fn read_memory(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, filename)): Path<(String, String)>,
) -> ServerResult<Json<MemoryFileResponse>> {
    ensure_sdk_task(&sdk, &task_id)?;
    if crate::hosted_workspace::served_by_executors(&state) {
        validate_memory_filename(&filename)?;
        let workspace = hosted_memory_workspace(&state, &tenant_ctx, &task_id).await?;
        let file = workspace
            .read(
                ah_executor_control_proto::WorkspaceScope::TaskState,
                &memory_relative_path(&filename),
                MEMORY_FILE_LIMIT_BYTES,
            )
            .await?
            .ok_or_else(|| ServerError::NotFound(format!("memory file '{filename}' not found")))?;
        let content = String::from_utf8(file.bytes)
            .map_err(|err| ServerError::Internal(format!("failed to read memory file: {err}")))?;
        let size = content.len() as u64;
        return Ok(Json(MemoryFileResponse {
            filename,
            etag: etag_for_bytes(content.as_bytes()),
            content: Some(content),
            size,
        }));
    }
    let file = local_memory_file(&state, &tenant_ctx, &task_id, &filename).await?;
    let content = file
        .read()
        .await
        .map_err(|err| task_file_error("failed to read memory file", &err))?
        .ok_or_else(|| ServerError::NotFound(format!("memory file '{filename}' not found")))?;
    let content = String::from_utf8(content)
        .map_err(|err| ServerError::Internal(format!("failed to read memory file: {err}")))?;
    let size = content.len() as u64;
    Ok(Json(MemoryFileResponse {
        filename,
        etag: etag_for_bytes(content.as_bytes()),
        content: Some(content),
        size,
    }))
}

pub async fn write_memory(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, filename)): Path<(String, String)>,
    Json(request): Json<MemoryWriteRequest>,
) -> ServerResult<Json<MemoryFileResponse>> {
    ensure_sdk_task(&sdk, &task_id)?;
    if crate::hosted_workspace::served_by_executors(&state) {
        validate_memory_filename(&filename)?;
        let workspace = hosted_memory_workspace(&state, &tenant_ctx, &task_id).await?;
        enforce_hosted_memory_size(&workspace, &filename, request.content.len() as u64).await?;
        workspace
            .write(
                &memory_relative_path(&filename),
                request.content.as_bytes(),
                false,
                None,
                MEMORY_FILE_LIMIT_BYTES,
            )
            .await?;
        return Ok(Json(MemoryFileResponse {
            filename,
            size: request.content.len() as u64,
            etag: etag_for_bytes(request.content.as_bytes()),
            content: None,
        }));
    }
    let file = local_memory_file(&state, &tenant_ctx, &task_id, &filename).await?;
    enforce_memory_size(&file.workspace, &filename, request.content.len() as u64).await?;
    file.write(request.content.as_bytes())
        .await
        .map_err(|err| task_file_error("failed to write memory file", &err))?;
    Ok(Json(MemoryFileResponse {
        filename,
        size: request.content.len() as u64,
        etag: etag_for_bytes(request.content.as_bytes()),
        content: None,
    }))
}

pub async fn append_memory(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path((task_id, filename)): Path<(String, String)>,
    Json(request): Json<MemoryAppendRequest>,
) -> ServerResult<Json<MemoryFileResponse>> {
    ensure_sdk_task(&sdk, &task_id)?;
    if crate::hosted_workspace::served_by_executors(&state) {
        validate_memory_filename(&filename)?;
        let workspace = hosted_memory_workspace(&state, &tenant_ctx, &task_id).await?;
        let relative = memory_relative_path(&filename);
        let current = workspace
            .stat(
                ah_executor_control_proto::WorkspaceScope::TaskState,
                &relative,
            )
            .await?
            .map(|entry| entry.size)
            .unwrap_or(0);
        enforce_hosted_memory_size(&workspace, &filename, current + request.entry.len() as u64)
            .await?;
        // The executor appends under its per-file lock, and refuses a result
        // over the file limit, so two concurrent appends both land.
        let entry = workspace
            .write(
                &relative,
                request.entry.as_bytes(),
                true,
                None,
                MEMORY_FILE_LIMIT_BYTES,
            )
            .await?;
        let etag = entry.blake3.as_deref().map(|hash| format!("\"{hash}\"")).ok_or_else(|| {
            ServerError::Internal("the executor returned no content hash".to_string())
        })?;
        return Ok(Json(MemoryFileResponse {
            filename,
            size: entry.size,
            etag,
            content: None,
        }));
    }
    let file = local_memory_file(&state, &tenant_ctx, &task_id, &filename).await?;
    // Only a file that is not there is an empty one: what cannot be read is not
    // replaced.
    let failed = |err: std::io::Error| task_file_error("failed to append memory file", &err);
    let mut bytes = file.read().await.map_err(failed)?.unwrap_or_default();
    bytes.extend_from_slice(request.entry.as_bytes());
    enforce_memory_size(&file.workspace, &filename, bytes.len() as u64).await?;
    file.write(&bytes).await.map_err(failed)?;
    Ok(Json(MemoryFileResponse {
        filename,
        size: bytes.len() as u64,
        etag: etag_for_bytes(&bytes),
        content: None,
    }))
}

pub async fn search_memory(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(request): Json<MemorySearchRequest>,
) -> ServerResult<Json<MemorySearchResponse>> {
    ensure_sdk_task(&sdk, &task_id)?;
    if request.query.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "memory search query cannot be empty".to_string(),
        ));
    }
    let query = request.query.to_lowercase();
    let query_len = request.query.len();
    if crate::hosted_workspace::served_by_executors(&state) {
        let workspace = hosted_memory_workspace(&state, &tenant_ctx, &task_id).await?;
        let entries = workspace
            .list(
                ah_executor_control_proto::WorkspaceScope::TaskState,
                MEMORY_RELATIVE_DIRECTORY,
                1,
                ah_executor_control_proto::workspace::MAX_WORKSPACE_LIST_ENTRIES,
            )
            .await?
            .unwrap_or_default();
        let mut results = Vec::new();
        for entry in entries {
            let Some(filename) = entry.path.rsplit('/').next().map(str::to_string) else {
                continue;
            };
            if entry.kind != ah_executor_control_proto::WorkspaceEntryKind::File
                || !is_valid_memory_filename(&filename)
            {
                continue;
            }
            let content = workspace
                .read(
                    ah_executor_control_proto::WorkspaceScope::TaskState,
                    &entry.path,
                    MEMORY_FILE_LIMIT_BYTES,
                )
                .await?
                .and_then(|file| String::from_utf8(file.bytes).ok())
                .unwrap_or_default();
            let lower = content.to_lowercase();
            let Some(idx) = lower.find(&query) else {
                continue;
            };
            results.push(MemorySearchMatch {
                filename,
                snippet: snippet_around(&content, idx, query_len),
                score: 1.0,
            });
        }
        return Ok(Json(rank_memory_matches(results, request.limit)));
    }
    let task = task_record(&state, &tenant_ctx, &task_id).await?;
    let workspace = task_workspace(&state.config, &task, &task_id)?;
    let results = search_memory_files(workspace, query, query_len)
        .await
        .map_err(|err| task_file_error("failed to read memory directory", &err))?;

    Ok(Json(rank_memory_matches(results, request.limit)))
}

/// The memory files of the workspace that hold `query`, which is lower case.
/// A file that cannot be read, or is over the file limit, is passed over.
async fn search_memory_files(
    workspace: PathBuf,
    query: String,
    query_len: usize,
) -> std::io::Result<Vec<MemorySearchMatch>> {
    crate::workspace_files::blocking(move || {
        let mut results = Vec::new();
        for (filename, _) in list_memory_files(&workspace)? {
            let Some(filename) = filename.to_str().filter(|name| is_valid_memory_filename(name))
            else {
                continue;
            };
            let content = LocalTaskStateFile::memory(workspace.clone(), filename)
                .read_blocking()
                .ok()
                .flatten()
                .and_then(|content| String::from_utf8(content).ok())
                .unwrap_or_default();
            let Some(idx) = content.to_lowercase().find(&query) else {
                continue;
            };
            results.push(MemorySearchMatch {
                filename: filename.to_string(),
                snippet: snippet_around(&content, idx, query_len),
                score: 1.0,
            });
        }
        Ok(results)
    })
    .await
}

/// Order memory-search matches best first (filename breaks ties) and keep the
/// requested number (default 5, at most 25).
fn rank_memory_matches(
    mut results: Vec<MemorySearchMatch>,
    limit: Option<usize>,
) -> MemorySearchResponse {
    results.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.filename.cmp(&right.filename))
    });
    results.truncate(limit.unwrap_or(5).min(25));
    MemorySearchResponse { results }
}

pub async fn send_notification(
    Extension(_sdk): Extension<SdkAuthContext>,
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<SendNotificationRequest>,
) -> ServerResult<Json<SendNotificationResponse>> {
    if request.title.trim().is_empty() || request.body.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "notification title and body are required".to_string(),
        ));
    }

    let id = MessageId::new();
    let mut content = request.body;
    if !request.links.is_empty() {
        content.push_str("\n\n");
        for link in request.links {
            content.push_str(&format!("- [{}]({})\n", link.label, link.href));
        }
    }

    let message = ChannelMessage {
        id: id.clone(),
        content,
        urgency: parse_urgency(&request.urgency)?,
        title: Some(request.title),
        category: Some(request.category),
        conversation: None,
    };

    // M1: build a tenant-scoped router on the fly from the DB-backed
    // channel registry.  The shared startup-built router is the
    // single-bot dispatcher's view (M3 will replace this with a
    // per-tenant supervisor).
    let router = crate::dependencies::build_tenant_channel_router_from_store(
        state.channel_store.as_ref(),
        &tenant_ctx,
    )
    .await;
    match router.route(&message) {
        Ok(message_id) => Ok(Json(SendNotificationResponse {
            id: message_id.0,
            delivered: true,
            error: None,
        })),
        Err(err) => Ok(Json(SendNotificationResponse {
            id: id.0,
            delivered: false,
            error: Some(err.to_string()),
        })),
    }
}

/// `POST /api/v1/ask` — the provider fan-out the ah-lib loops are built on.
///
/// Deliberately NOT task-scoped. An ask is a question to a model; it belongs to
/// no task's workspace, reads no task state and writes none, so putting it
/// under `/tasks/:id` would model a relationship that does not exist. It sits
/// beside the other unscoped SDK routes (`GET /sdk`,
/// `POST /manager/notifications`).
///
/// **Authorization.** Every task-scoped SDK handler calls
/// [`ensure_sdk_task`] to check the path's task id against the token's. There
/// is no path id here, so this endpoint authorizes on the token's validity
/// alone — the middleware has already verified the signature, the `sdk` scope,
/// the tenant and that the token's task is not terminal. That is a deliberate
/// line, not an omission: it is the same posture as
/// `POST /manager/notifications`, and it is stated explicitly because `ask` is
/// the one SDK capability that spends real money on the caller's behalf.
///
/// **Role.** Also deliberately not gated to `{manager, supervisor}` the way
/// `spawnSession` and `writeLoopState` are. Those are gated because a
/// prompt-injected implementer could fan out work or forge campaign state;
/// `ask` can do neither. Reviewers, triage passes and consolidation sub-agents
/// all legitimately need it, and gating it would only push loop authors into
/// laundering asks through a manager session. The spend exposure is bounded by
/// [`crate::ask_service::AskAccounting`] instead.
/// **Accounting.** The ask is charged to the token's task by
/// [`crate::ask_service::AskAccounting`] *and* recorded as a nested session of
/// it by [`record_ask_session`]. The counter alone answers "how many asks has
/// this task made"; the session answers "which provider, which model, how long"
/// — the questions a per-task total cannot, and the ones cost attribution needs.
pub async fn ask(
    // Optional so a caller that presents no SDK token is told to authenticate
    // rather than tripping axum's missing-extension rejection, which surfaces
    // as an opaque 500. Ask is an SDK capability: spend is accounted against
    // the token's task, so there is no meaningful unauthenticated form of it.
    sdk: Option<Extension<SdkAuthContext>>,
    // Present whenever an SDK token authorized the request — the middleware
    // inserts it alongside `SdkAuthContext`. Optional for the same reason.
    tenant_ctx: Option<Extension<TenantContext>>,
    State(state): State<AppState>,
    Json(request): Json<crate::ask_service::AskRequest>,
) -> ServerResult<Json<AskResponse>> {
    let Some(Extension(sdk)) = sdk else {
        return Err(ServerError::Auth(
            "ask requires an SDK token (`Authorization: AhSdkToken <token>`)".to_string(),
        ));
    };
    if request.prompt.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "ask prompt cannot be empty".to_string(),
        ));
    }
    // An ask fans out to agent CLIs that no limit of the task bounds, so a task
    // that has one may not ask.
    let tenant_for_check =
        tenant_ctx.as_ref().map(|Extension(ctx)| ctx.clone()).unwrap_or_default();
    Box::pin(crate::task_limits::refuse_work_without_the_tasks_limits(
        &state.db,
        &state.db,
        &tenant_for_check,
        Some(&sdk.task_id),
        crate::task_limits::Entry::New("an ask"),
    ))
    .await?;

    // Two ceilings, and they bound different things. `AskAccounting` bounds the
    // NUMBER of asks, which is what catches a loop that is looping; the spend
    // budget bounds what they COST, which is what catches a campaign that is
    // working but cannot afford to. Both are checked before a provider is
    // reached, because an ask that has been dispatched has already spent the
    // money whatever the response says.
    let tenant_ctx = tenant_ctx.map(|Extension(ctx)| ctx).unwrap_or_default();
    let required = crate::budget::ask_estimate_tokens(ask_provider_count(&request));
    // Both checks run under the task's and then the organization's admission
    // locks, the order every admission takes them in (`crate::spend_admission`),
    // so they read what every admission committed before them in any server
    // process. An ask holds no reservation while it runs, so the locks are
    // released once it is admitted.
    let target = crate::spend_dispatch::task_target(&state, &tenant_ctx, &sdk.task_id).await?;
    {
        let _locks = crate::spend_admission::AdmissionLocks::take(
            &state,
            &target.org_id,
            Some(&sdk.task_id),
        )
        .await?;
        let existing = task_sessions(&state, &tenant_ctx, &sdk.task_id).await?;
        let budget = task_budget_snapshot_for(&state, &existing).await?;
        // An ask runs on no model the price table can name and reports no
        // token counts, so its dollar cost cannot be bounded: under a usd
        // ceiling it is refused rather than charged at an invented rate (EP14).
        if budget.unit == crate::budget::BudgetUnit::Usd {
            return Err(ServerError::BadRequest(
                "an ask cannot be admitted under a usd spend ceiling: asks run on no model the \
                 price table prices and report no token usage, so their cost could not be bounded"
                    .to_string(),
            ));
        }
        if !budget.admits(required) {
            return Err(ServerError::BudgetExhausted(Box::new(
                budget.refuse(required, "an ask"),
            )));
        }
        // The hierarchical caps of the organization, team, role and campaign
        // (`specs/Spend-Circuit-Breakers.md` §"Boundary 2"). An ask has no
        // model the table can price, so a usd cap anywhere in the hierarchy
        // refuses it. The organization's in-flight reservations count, this
        // campaign's and every other's.
        let read =
            crate::spend_dispatch::read_scope(&state, &tenant_ctx, &target, &existing).await?;
        crate::spend_dispatch::admit_dispatch(
            &state,
            &target,
            &read.in_flight,
            &crate::spend_dispatch::DispatchRequest {
                role: crate::budget::ASK_ROLE,
                usd_microdollars: None,
                model: "",
                tokens: required.ceil() as u64,
            },
        )
        .await?;
    }

    let spent = state.ask_accounting.charge(&sdk.task_id).map_err(|limit| {
        ServerError::TooManyRequests(format!(
            "task {} has reached its ask ceiling of {limit}; \
             a loop that needs more asks than this is looping, not working",
            sdk.task_id
        ))
    })?;

    // A fan-out that could not be attempted is a property of the deployment,
    // not a bug in the request — no engine installed, no provider available,
    // no profile authenticated. `Internal` would flatten all of those to
    // "Internal server error" and strand the loop author with nothing to act
    // on, so the cause is reported.
    // A declared shape is compiled before a single provider is reached: an
    // unusable schema is the caller's mistake, and discovering it after the
    // fan-out has spent money would charge them for it.
    if let Some(schema) = request.schema.as_ref() {
        crate::output_schema::compile(schema).map_err(|err| {
            ServerError::BadRequest(format!("ask schema is not a valid JSON Schema: {err}"))
        })?;
    }

    let started_at = chrono::Utc::now();
    let clock = std::time::Instant::now();
    let mut dispatch = request.clone();
    if let Some(schema) = request.schema.as_ref() {
        dispatch
            .prompt
            .push_str(&crate::output_schema::structured_output_instruction(schema));
    }
    let mut results = state
        .ask_service
        .ask(&dispatch)
        .await
        .map_err(ServerError::ServiceUnavailable)?;
    if let Some(schema) = request.schema.as_ref() {
        enforce_ask_schema(&state, &request, schema, &mut results).await;
    }
    let elapsed_ms = clock.elapsed().as_millis() as u64;

    // Book the ask against its task as a nested session. Best-effort by
    // design: the providers have already answered and the money is already
    // spent, so failing the response over a bookkeeping write would throw away
    // a result the caller paid for. The failure is logged loudly instead.
    if let Err(err) = record_ask_session(
        &state,
        &tenant_ctx,
        &sdk.task_id,
        &request,
        &results,
        started_at,
        elapsed_ms,
    )
    .await
    {
        tracing::warn!(
            task_id = %sdk.task_id,
            error = %err,
            "failed to record the ask as a sub-session; the answer is still returned"
        );
    }

    // Badge attribution of a deep-research ask to the session the token was
    // minted for. Best effort for the same reason as the booking above.
    if request.modality == crate::ask_service::AskModality::DeepResearch {
        record_sdk_deep_research_briefs(&state, &tenant_ctx, &sdk, &results).await;
    }

    Ok(Json(AskResponse {
        results,
        asks_spent: spent,
        ask_limit: state.ask_accounting.limit(),
    }))
}

/// Attribute the briefs of a completed deep-research ask to the calling
/// session (`specs/Public-Telemetry-Badges.md` § "Deep research briefs"):
/// one `SessionDeepResearchCompleted` event per provider whose brief
/// completed — no error, non-empty content — added to the session the SDK
/// token's session claim names ([`SdkAuthContext::session_id`]), so it lands
/// in that session's durable event log and `events.ahr`. The event carries
/// the blinded `brief_id` and the provider mapping `ah ask --deep-research`
/// uses ([`ah_badge_attribution::research`]), never the brief.
///
/// Records nothing when the token carries no session claim (an `ah exec`
/// workflow's token, a REST caller's), or when the claimed session is not a
/// session of the token's task in the token's tenant: the claim is signed,
/// but it is re-checked here so attribution never reaches a session outside
/// the scope the rest of the token is confined to. Never fails the ask, whose
/// answer the caller has already paid for; returns how many briefs it
/// recorded.
async fn record_sdk_deep_research_briefs(
    state: &AppState,
    tenant_ctx: &TenantContext,
    sdk: &SdkAuthContext,
    results: &[crate::ask_service::AskProviderResult],
) -> usize {
    let Some(session_id) = sdk.session_id.as_deref().filter(|id| !id.trim().is_empty()) else {
        return 0;
    };
    match crate::sdk_auth::session_belongs_to_task(state, tenant_ctx, session_id, &sdk.task_id)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(
                task_id = %sdk.task_id,
                session_id,
                "the SDK token's session claim names no session of its task; \
                 the deep-research ask is not attributed"
            );
            return 0;
        }
        Err(err) => {
            tracing::warn!(
                task_id = %sdk.task_id,
                session_id,
                error = %err,
                "could not check the SDK token's session claim; \
                 the deep-research ask is not attributed"
            );
            return 0;
        }
    }

    let completed_at = u64::try_from(chrono::Utc::now().timestamp()).unwrap_or(0);
    let mut recorded = 0;
    for result in results.iter().filter(|r| r.error.is_none() && !r.content.trim().is_empty()) {
        let event = ah_rest_api_contract::SessionEvent::session_deep_research_completed(
            session_id,
            ah_badge_attribution::research::provider_for(&result.provider),
            ah_badge_attribution::research::brief_id(&result.content),
            completed_at,
        );
        match state.session_store.add_session_event(session_id, event).await {
            Ok(()) => recorded += 1,
            Err(err) => tracing::warn!(
                session_id,
                provider = %result.provider,
                "could not record a deep-research brief: {err:#}"
            ),
        }
    }
    recorded
}

/// How many providers this ask is about to reach.
///
/// Read off the request rather than off the answer, because admission has to be
/// decided BEFORE the fan-out: by the time the results are back the money is
/// spent. `include` is exact; `--all` is charged
/// [`ASK_FANOUT_PROVIDER_ESTIMATE`], which is what a configured deployment
/// typically has online. The settled charge, recorded on the ask's session, uses
/// the provider count that actually answered.
fn ask_provider_count(request: &crate::ask_service::AskRequest) -> usize {
    if !request.include.is_empty() {
        return request.include.len();
    }
    if request.all {
        return ASK_FANOUT_PROVIDER_ESTIMATE;
    }
    1
}

/// Providers an `--all` fan-out is assumed to reach, for admission purposes.
const ASK_FANOUT_PROVIDER_ESTIMATE: usize = 4;

/// Hold every provider's answer to the declared schema, repairing in place.
///
/// Runs on THIS side of the SDK boundary, using the same validator
/// `submitResult` uses ([`crate::output_schema`]), so an answer accepted by one
/// surface cannot be rejected by the other.
///
/// Per provider, and never as a fan-out-wide verdict: a provider whose answer
/// did not validate is re-asked with the validator's own words fed back — the
/// bounded, errors-verbatim shape M9's voice-lint repair established — and if it
/// still cannot comply it is reported as a result carrying `error`. Its siblings
/// keep their validated values. Three of four answering in shape is a success
/// that names the one that could not; the alternative, throwing the whole
/// fan-out away, discards three answers the caller already paid for.
async fn enforce_ask_schema(
    state: &AppState,
    original: &crate::ask_service::AskRequest,
    schema: &Value,
    results: &mut [crate::ask_service::AskProviderResult],
) {
    let budget = original
        .schema_repair_attempts
        .unwrap_or(crate::output_schema::DEFAULT_OUTPUT_REPAIR_ATTEMPTS);

    for result in results.iter_mut() {
        // A provider that already failed for its OWN reasons — down, timed out,
        // unauthenticated — is not a schema failure and must keep its message.
        if result.error.is_some() {
            continue;
        }

        let mut content = result.content.clone();
        let mut attempt = 0u32;
        loop {
            let parsed = crate::output_schema::extract_json(&content);
            let violations = match parsed.as_ref() {
                Some(value) => match crate::output_schema::validate(schema, value) {
                    Ok(()) => {
                        result.content = content;
                        result.value = parsed;
                        break;
                    }
                    Err(violations) => violations,
                },
                None => vec![crate::output_schema::SchemaViolation {
                    path: "/".to_string(),
                    message: "the answer contained no JSON document".to_string(),
                }],
            };

            if attempt >= budget {
                result.error = Some(format!(
                    "provider could not satisfy the requested schema after \
                     {budget} repair attempt(s):\n{}",
                    crate::output_schema::violations_text(&violations)
                ));
                result.value = None;
                result.content = content;
                break;
            }
            attempt += 1;

            let mut repair = original.clone();
            repair.prompt = crate::output_schema::structured_output_repair_instruction(
                &original.prompt,
                schema,
                &content,
                &violations,
            );
            // Re-ask THIS provider, by name. Keying the repair on content — the
            // provider that failed — rather than on position keeps a fan-out's
            // repairs independent of the order its answers arrived in.
            repair.include = vec![result.provider.clone()];
            repair.exclude = Vec::new();
            repair.all = false;
            repair.service = None;

            match state.ask_service.ask(&repair).await {
                Ok(retry) => {
                    match retry.into_iter().find(|entry| entry.provider == result.provider) {
                        Some(entry) if entry.error.is_none() => content = entry.content,
                        Some(entry) => {
                            result.error = Some(format!(
                                "provider failed while repairing its answer to the requested \
                             schema: {}",
                                entry.error.unwrap_or_else(|| "unknown error".to_string())
                            ));
                            result.value = None;
                            result.content = content;
                            break;
                        }
                        None => {
                            result.error = Some(
                                "provider did not answer the schema-repair re-ask".to_string(),
                            );
                            result.value = None;
                            result.content = content;
                            break;
                        }
                    }
                }
                Err(err) => {
                    result.error = Some(format!("schema repair could not be attempted: {err}"));
                    result.value = None;
                    result.content = content;
                    break;
                }
            }
        }
    }
}

/// Register one ask as a nested session of its task.
///
/// `AskAccounting` counts asks per task, which bounds a runaway loop but makes
/// every ask look alike. Cost does not: a `--deep-research` round against four
/// browser providers and an `--instant` one against a local CLI differ by
/// orders of magnitude. Recording the ask as a session — the same shape
/// [`spawn_sub_session`] creates, carrying provider, model and duration — makes
/// the spend attributable per ask, and makes asks visible in `readTaskSessions`
/// and the session tree beside the sub-sessions the loop spawned.
///
/// The session is born terminal: an ask is a completed round-trip by the time
/// it is recorded, not a process to supervise. A `Completed` status event is
/// emitted so `GET /tasks/:id/sessions`, which reconciles status from the event
/// log, agrees.
#[allow(clippy::too_many_arguments)]
async fn record_ask_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: &crate::ask_service::AskRequest,
    results: &[crate::ask_service::AskProviderResult],
    started_at: chrono::DateTime<chrono::Utc>,
    elapsed_ms: u64,
) -> ServerResult<String> {
    let task = task_record(state, tenant_ctx, task_id).await?;
    let owning_team = task_team_scope(state, tenant_ctx, task_id).await?;
    let existing = task_sessions(state, tenant_ctx, task_id).await?;
    // Only real sessions make a usable template; another ask's record would
    // propagate its own synthesised shape forward.
    let template = existing.iter().find(|session| {
        session.task.labels.get("sdk.role").map(String::as_str) != Some(ASK_SESSION_ROLE)
    });

    let session_id = uuid::Uuid::new_v4().to_string();
    let ended_at = started_at + chrono::Duration::milliseconds(elapsed_ms as i64);
    let workspace_path = task
        .workspace_path
        .clone()
        .or_else(|| template.map(|session| session.workspace.mount_path.clone()))
        .unwrap_or_else(|| ".".to_string());

    // The fan-out's own vocabulary, so an operator reading the labels sees the
    // `ah ask` flags they would have typed.
    let mut labels = HashMap::new();
    labels.insert("sdk.role".to_string(), ASK_SESSION_ROLE.to_string());
    labels.insert(
        "ask.modality".to_string(),
        serde_json::to_value(request.modality)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "deep-research".to_string()),
    );
    labels.insert("ask.durationMs".to_string(), elapsed_ms.to_string());
    labels.insert("ask.providerCount".to_string(), results.len().to_string());
    // What this ask cost the task's spend budget. An ESTIMATE, and labelled as
    // one: a browser-driven fan-out reports no token counts, so there is nothing
    // to measure. Recording it here rather than in a counter keeps ask spend on
    // the same derived path as session spend — `GET /budget` reads one rule, not
    // two. Settled against the providers that actually answered, which is why
    // this can differ from the figure admission was checked against.
    labels.insert(
        crate::budget::ASK_CHARGE_LABEL.to_string(),
        crate::budget::ask_estimate_tokens(results.len()).to_string(),
    );
    labels.insert(
        "ask.provider".to_string(),
        results
            .iter()
            .map(|result| result.provider.as_str())
            .collect::<Vec<_>>()
            .join(","),
    );
    labels.insert(
        "ask.model".to_string(),
        results
            .iter()
            .map(|result| result.model.as_deref().unwrap_or("unknown"))
            .collect::<Vec<_>>()
            .join(","),
    );
    // A fan-out bills per provider, so the per-provider breakdown is kept
    // alongside the summary: the joined labels answer "what did this ask use",
    // this answers "what did each leg of it cost".
    if let Ok(breakdown) = serde_json::to_string(
        &results
            .iter()
            .map(|result| {
                serde_json::json!({
                    "provider": result.provider,
                    "model": result.model,
                    "durationMs": result.duration_ms,
                    "error": result.error,
                })
            })
            .collect::<Vec<_>>(),
    ) {
        labels.insert("ask.results".to_string(), breakdown);
    }

    // Attribute the session to the provider that answered where that provider
    // is an agent this deployment knows. A chat service (`chatgpt`, `gemini-web`)
    // is not an `AgentSoftware`, so those keep the template's agent and are
    // identified by the `ask.provider` label instead — the label is the
    // authority, the agent field only a convenience for existing session views.
    let mut agent = template
        .map(|session| session.agent.clone())
        .unwrap_or_else(|| configured_default_agent(&state.config.execution));
    ah_domain_types::manager_feed_launch::remove_manager_launch_settings(&mut agent.settings);
    if let Some(first) = results.first() {
        if let Ok(software) = first.provider.parse::<AgentSoftware>() {
            agent.agent = AgentSoftwareBuild {
                software,
                version: "latest".to_string(),
            };
        }
        if let Some(model) = first.model.clone().filter(|model| !model.trim().is_empty()) {
            agent.model = model;
        }
        agent.display_name = Some(first.provider.clone());
    }

    let session = Session {
        cost: None,
        id: session_id.clone(),
        org_id: Some(tenant_ctx.org_id().as_ref().to_string()),
        project_id: template.and_then(|session| session.project_id.clone()),
        task: TaskInfo {
            prompt: request.prompt.clone(),
            attachments: HashMap::new(),
            labels: labels.clone(),
        },
        agent,
        runtime: template.map(|session| session.runtime.clone()).unwrap_or_else(default_runtime),
        workspace: WorkspaceInfo {
            branch_id: None,
            // A copy of the template's workspace opts in only where the template did.
            continuous_snapshots: Some(match template {
                Some(session) => crate::auto_snapshot::inherited_continuous_snapshots(
                    &session.workspace,
                    &session.workspace.snapshot_provider,
                ),
                None => ah_rest_api_contract::ContinuousSnapshots::Off,
            }),
            transport: None,
            snapshot_provider: template
                .map(|session| session.workspace.snapshot_provider.clone())
                .unwrap_or_else(|| "in_place".to_string()),
            snapshot_preference: template
                .map(|session| session.workspace.snapshot_preference.clone())
                .unwrap_or_default(),
            mount_path: workspace_path.clone(),
            host: template.and_then(|session| session.workspace.host.clone()),
            devcontainer_details: template
                .and_then(|session| session.workspace.devcontainer_details.clone()),

            bound_clone: None,
        },
        vcs: template.map(|session| session.vcs.clone()).unwrap_or_else(|| VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        }),
        sandbox: None,
        llm_provider: None,
        status: SessionStatus::Completed,
        created_at: started_at,
        updated_at: ended_at,
        started_at: Some(started_at),
        ended_at: Some(ended_at),
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{session_id}"),
            events: format!("/api/v1/sessions/{session_id}/events"),
            logs: format!("/api/v1/sessions/{session_id}/logs"),
        },
        // An ask is work done for the task: it sorts with the task's sessions.
        priority: template.map(|session| session.priority).unwrap_or_default(),
        origin_front_end: Default::default(),
        allowed_tools: None,
    };

    let launch_params = TaskLaunchParamsRecord {
        id: 0,
        session_id: session_id.clone(),
        prompt: request.prompt.clone(),
        repo_url: session
            .vcs
            .repo_url
            .as_deref()
            .and_then(ah_rest_api_contract::redact_remote_url),
        branch: session.vcs.branch.clone(),
        commit: session.vcs.commit.clone(),
        delivery: None,
        instances: Some(1),
        labels: Some(serde_json::to_string(&labels).unwrap_or_default()),
        browser_automation: 1,
        browser_profile: request.browser_profile.clone(),
        chatgpt_username: None,
        codex_workspace: Some(workspace_path),
    };

    let internal = InternalSession {
        created_from_request: true,
        extensions_request: None,
        manager_request: None,
        provisioned_workspace_cleanup: None,
        session,
        logs: Vec::new(),
        events: vec![ah_rest_api_contract::SessionEvent::status(
            SessionStatus::Completed,
            ended_at.timestamp_millis() as u64,
        )],
        observed_timeline: None,
        output: None,
        fleet_assignment: None,
        completion_criteria: None,
    };
    state
        .session_store
        .insert_session_for_team(
            internal,
            Some(task_id.to_string()),
            Some(launch_params),
            owning_team.as_ref(),
        )
        .await
        .map_err(|err| ServerError::Internal(format!("failed to record ask session: {err}")))?;

    Ok(session_id)
}

/// The `sdk.role` an ask's session carries.
///
/// Deliberately outside [`validate_sub_session_role`]'s set: those are roles a
/// loop may ASK for when spawning, and no caller spawns an ask session — the
/// server writes it after the fact.
const ASK_SESSION_ROLE: &str = "ask";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskResponse {
    /// One record per provider, in the shape `ah ask --json` prints. A provider
    /// that failed appears here carrying `error`, so a caller can report which
    /// of four providers went down rather than just "no answer".
    pub results: Vec<crate::ask_service::AskProviderResult>,
    /// Asks this task has now spent, so a long campaign can see itself
    /// approaching the ceiling instead of hitting it.
    pub asks_spent: u64,
    pub ask_limit: u64,
}

async fn require_tenant_parent_sessions(
    state: &AppState,
    tenant_ctx: &TenantContext,
    parent_session_ids: &[String],
    continues_from: Option<&str>,
    owning_team: Option<&TeamId>,
) -> ServerResult<()> {
    let mut unique_parent_ids = HashSet::new();
    for parent_session_id in parent_session_ids {
        if parent_session_id.trim().is_empty() {
            return Err(ServerError::BadRequest(
                "parent session id cannot be empty".to_string(),
            ));
        }
        unique_parent_ids.insert(parent_session_id.as_str());
    }
    if let Some(parent_session_id) = continues_from {
        if parent_session_id.trim().is_empty() {
            return Err(ServerError::BadRequest(
                "continuesFrom cannot be empty".to_string(),
            ));
        }
        unique_parent_ids.insert(parent_session_id);
    }

    let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
    for parent_session_id in unique_parent_ids {
        let parent_scope = state
            .session_store
            .session_team_scope_for_tenant(
                parent_session_id,
                tenant_ctx.org_id().as_ref(),
                allow_unscoped,
            )
            .await
            .map_err(|e| ServerError::Internal(format!("failed to look up parent session: {e}")))?
            .ok_or_else(|| ServerError::SessionNotFound(parent_session_id.to_string()))?;
        if parent_scope.as_deref() != owning_team.map(TeamId::as_str) {
            return Err(ServerError::SessionNotFound(parent_session_id.to_string()));
        }
    }

    Ok(())
}

/// The command a hosted sub-session's executor is handed: for an execution
/// session, the `ExecuteOperation` built from its operation's durable record
/// and the task's sandbox; otherwise the agent launch.
///
/// Its own (boxed) future rather than a branch of [`admit_sub_session`]: the
/// launch-envelope read and the request building are only reached on a hosted
/// deployment, and inlined they widened the admission's unoptimized poll frame
/// for every caller.
pub(crate) async fn hosted_execute_request(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    session: &Session,
    prompt: &str,
    hosted_execution: Option<&(
        crate::operation_execution::ExecutionTarget,
        crate::task_operations::StoredOperation,
    )>,
) -> ServerResult<ah_executor_control_proto::PullRpcRequest> {
    let Some((target, stored)) = hosted_execution else {
        return Ok(crate::hosted_placement::execute_agent_request(
            &session.id,
            &session.agent.agent.software.to_string(),
            &session.agent.model,
            prompt,
            Some(session.workspace.mount_path.clone()),
            Some(session.workspace.snapshot_provider.clone()),
            Vec::new(),
        ));
    };
    let target = crate::operation_execution::ExecutionTarget {
        session_id: session.id.clone(),
        ..target.clone()
    };
    let envelope = crate::sub_session_workspace::stored_launch_envelope(
        state.db.as_ref(),
        tenant_ctx,
        task_id,
    )
    .await
    .map_err(ServerError::Internal)?;
    // A refusal is the request's own answer (the operation settles as
    // `dispatch_failed` with its sentence), not an internal failure, which
    // would leave the dispatch in doubt.
    let sandbox = crate::operation_execution::sandbox_spec(session, envelope.as_ref())
        .map_err(ServerError::BadRequest)?;
    let execution = crate::operation_execution::remote_request(
        stored,
        &target,
        session.workspace.mount_path.clone(),
        sandbox,
    )
    .map_err(ServerError::Internal)?;
    Ok(ah_executor_control_proto::PullRpcRequest::ExecuteOperation(
        execution,
    ))
}

/// The operation a hosted execution session runs, read from the operation's
/// durable record by the server-owned labels the dispatcher set: the target
/// (its session id still to be assigned) and the stored operation. An
/// execution session that names no operation, or one that is not a `script`
/// or `workflow` operation of this task, is refused before anything is
/// recorded.
async fn hosted_execution_operation(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: &SpawnSubSessionRequest,
) -> ServerResult<(
    crate::operation_execution::ExecutionTarget,
    crate::task_operations::StoredOperation,
)> {
    let labels = &request.server_labels;
    let operation_id = labels.get(crate::task_operations::OPERATION_LABEL).ok_or_else(|| {
        ServerError::Internal("an execution session must name its operation".to_string())
    })?;
    let attempt = labels
        .get(crate::task_operations::OPERATION_ATTEMPT_LABEL)
        .and_then(|raw| raw.parse::<u32>().ok())
        .ok_or_else(|| {
            ServerError::Internal("an execution session must name its attempt".to_string())
        })?;
    let row = ah_local_db::TaskOperationStore::new(state.db.as_ref(), tenant_ctx)
        .get(task_id, operation_id)
        .await
        .map_err(|err| ServerError::Internal(format!("read operation {operation_id}: {err}")))?
        .ok_or_else(|| {
            ServerError::Internal(format!(
                "execution session names operation {operation_id}, which task {task_id} does \
                 not have"
            ))
        })?;
    let stored =
        crate::task_operations::StoredOperation::from_row(row).map_err(ServerError::Internal)?;
    if !crate::task_operations::is_execution_kind(stored.record.kind) {
        return Err(ServerError::Internal(format!(
            "operation {operation_id} of kind {} has no execution",
            stored.record.kind
        )));
    }
    Ok((
        crate::operation_execution::ExecutionTarget {
            session_id: String::new(),
            operation_id: operation_id.clone(),
            attempt,
            task_id: task_id.to_string(),
            tenant: tenant_ctx.clone(),
        },
        stored,
    ))
}

/// The interpreter a `script` operation's executor must run (its pinned
/// interpreter); `None` for any other kind.
fn hosted_script_interpreter(stored: &crate::task_operations::StoredOperation) -> Option<&str> {
    if stored.record.kind != ah_rest_api_contract::workflow::OperationKind::Script {
        return None;
    }
    stored.record.pinned.as_ref()?.interpreter.as_deref()
}

/// The `<name>@<digest>` a `workflow` operation's executor must register;
/// `None` for a script, which any `operations.program` executor runs.
fn hosted_workflow_pin(stored: &crate::task_operations::StoredOperation) -> Option<String> {
    if stored.record.kind != ah_rest_api_contract::workflow::OperationKind::Workflow {
        return None;
    }
    let pinned = stored.record.pinned.as_ref()?;
    Some(ah_executor_control_proto::workflow_pin(
        &pinned.name,
        &pinned.digest,
    ))
}

/// Where a hosted task's work is placed: the task's team, the principal it is
/// placed for (the task's owner), its envelope's requirements, and the
/// executor it already runs on, which `create_sub_session` prefers.
pub(crate) struct HostedTaskFleet {
    pub(crate) team: Option<TeamId>,
    pub(crate) owner_user: Option<String>,
    pub(crate) task_requires: Vec<ah_domain_types::executor_features::RequiredFeature>,
    pub(crate) task_executor: Option<String>,
}

impl HostedTaskFleet {
    /// The placement query of work with `required_features` in this fleet.
    pub(crate) fn query<'a>(
        &'a self,
        required_features: &'a [ah_domain_types::executor_features::RequiredFeature],
    ) -> crate::hosted_placement::PlacementQuery<'a> {
        crate::hosted_placement::PlacementQuery {
            team: self.team.as_ref().map(TeamId::as_str),
            required_executor: None,
            preferred_executor: self.task_executor.as_deref(),
            required_features,
            owner_user: self.owner_user.as_deref(),
        }
    }
}

/// Read `task_id`'s [`HostedTaskFleet`] — the same team, principal,
/// requirements and preferred executor `create_sub_session` places a
/// sub-session with.
pub(crate) async fn hosted_task_fleet(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<HostedTaskFleet> {
    let task = task_record(state, tenant_ctx, task_id).await?;
    let team = task_team_scope(state, tenant_ctx, task_id).await?;
    let sessions = task_sessions(state, tenant_ctx, task_id).await?;
    let task_executor = crate::hosted_placement::task_executor(
        state,
        tenant_ctx,
        &sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>(),
    )
    .await?;
    Ok(HostedTaskFleet {
        team,
        owner_user: crate::handlers::executor_enrollment::owner_principal(
            state.config.deployment_mode,
            task.created_by_user_id.as_deref(),
        ),
        task_requires: state.placements.task_requires(task_id),
        task_executor,
    })
}

async fn task_team_scope(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<Option<TeamId>> {
    TaskStore::for_database(state.db.as_ref(), tenant_ctx)
        .team_scope(&TaskId(task_id.to_string()))
        .await
        .map_err(|err| ServerError::Internal(format!("failed to resolve task team: {err}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.to_string()))
}

pub(crate) fn ensure_sdk_task(sdk: &SdkAuthContext, task_id: &str) -> ServerResult<()> {
    if sdk.task_id == task_id {
        Ok(())
    } else {
        Err(ServerError::Forbidden(
            "SDK token is scoped to a different task".to_string(),
        ))
    }
}

/// The first ROLE gate on the SDK surface.
///
/// Everything else on this surface is bounded by scope — the token names one
/// task, and a handler may only touch that task. That is the right bound for
/// almost every capability, and `submit_result` documents at length why a role
/// gate there would buy nothing. `putGraph` is the exception because of what it
/// reaches: not the caller's own record but the PLAN every sibling session in
/// the task is scheduled by.
///
/// An ALLOWLIST, not a denylist, and that direction is the point: a role
/// nothing in the vocabulary defines must be refused rather than admitted by
/// having escaped enumeration.
fn ensure_sdk_role(sdk: &SdkAuthContext, allowed: &[&str], capability: &str) -> ServerResult<()> {
    if allowed.iter().any(|role| *role == sdk.role) {
        Ok(())
    } else {
        Err(ServerError::Forbidden(format!(
            "{capability} is limited to {}; this token's role is '{}'",
            allowed.join(", "),
            sdk.role
        )))
    }
}

pub(crate) async fn task_record(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<ah_local_db::TaskRecord> {
    TaskStore::for_database(state.db.as_ref(), tenant_ctx)
        .get(&TaskId(task_id.to_string()))
        .await
        .map_err(|err| ServerError::Internal(format!("failed to load task: {err}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.to_string()))
}

/// The directory a task's `.ah/` state (loop state, graph, memory,
/// milestones) lives in: the task's workspace on THIS server.
///
/// In a hosted deployment that workspace is a tenant-chosen path on the
/// organization's executor, so a server-side copy at that path would be a
/// shadow no agent writes, which two organizations naming one path would share
/// (measured before Batch P1). The task-state routes there read and write the
/// task's real workspace on its executor instead ([`TaskStateFile::Hosted`],
/// [`crate::hosted_workspace`]); this refuses with `501` if a hosted path ever
/// reaches it, as a backstop.
pub(crate) fn task_workspace(
    config: &crate::config::ServerConfig,
    task: &ah_local_db::TaskRecord,
    task_id: &str,
) -> ServerResult<PathBuf> {
    crate::hosted_placement::refuse_server_filesystem(config, "Task state (`.ah/`)")?;
    let Some(workspace) = task.workspace_path.as_ref() else {
        return Err(ServerError::BadRequest(format!(
            "Task {task_id} has no workspace path configured"
        )));
    };
    Ok(PathBuf::from(workspace))
}

/// The sessions of task `task_id`, oldest first (creation time, then id).
///
/// The order is part of the contract: a sub-session that names no agent or
/// working copy inherits the task's FIRST session's
/// (`specs/Task-Orchestration-SDK.md` § "`spawnSession`", "Working
/// copies of sub-sessions"), and the first is the session the task was
/// created with. The session store answers in no defined order (its rows are
/// merged through a map), so without this a task with two sessions inherited
/// from either of them.
pub(crate) async fn task_sessions(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<Vec<Session>> {
    task_sessions_in(state.session_store.as_ref(), tenant_ctx, task_id).await
}

/// [`task_sessions`] over an explicit session store (see
/// [`observe_task_sessions_in`]).
pub(crate) async fn task_sessions_in(
    session_store: &dyn crate::models::SessionStore,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<Vec<Session>> {
    session_store
        .list_sessions_for_tenant(
            &FilterQuery {
                status: None,
                agent: None,
                project_id: None,
                org_id: None,
                task_id: Some(task_id.to_string()),
                ..FilterQuery::default()
            },
            tenant_ctx.org_id().as_ref(),
            false,
        )
        .await
        .map(|mut sessions| {
            sessions.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
            sessions
        })
        .map_err(|err| ServerError::Internal(format!("failed to list task sessions: {err}")))
}

/// The LAST-RESORT agent: what a session runs when neither the request, nor
/// the task, nor the deployment's configuration names one.
///
/// Prefer [`configured_default_agent`] at every call site that has an
/// [`AppState`] — this is the floor beneath it, not the default itself.
fn default_agent() -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "default".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Claude".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    }
}

/// The agent a session falls back to, as the DEPLOYMENT configured it.
///
/// `execution.default-agent` / `execution.default-model` are documented in
/// `specs/Configuration.md` as "the default agent to use when not
/// specified in [the] task creation request", and a sub-session is exactly
/// that case: `specs/Task-Orchestration-SDK.md` §`spawnSession` says
/// the server fills the rest of the request in "from the parent task's
/// `agents`" — and an `ah exec` workflow task deliberately carries NONE
/// (`ah-cli/src/exec_cmd.rs`: a workflow run must not launch an agent
/// session), so that merge has nothing to contribute and this is what
/// answers instead. Reading a hardcoded Claude there meant an operator who
/// configured `default-agent` still got Claude and nothing said so.
///
/// A configured name that is not a supported agent is reported and ignored
/// rather than failing the request: refusing to spawn is a worse answer than
/// spawning the documented fallback, and the warning names the typo.
/// The deployment's default agent when — and only when — an operator configured
/// one.
///
/// The difference from [`configured_default_agent`] is the whole of M22's
/// mechanism deliverable. `configured_default_agent` never says "nobody chose":
/// it starts from the built-in Claude of [`default_agent`] and overlays the
/// configuration onto it, so its answer is indistinguishable between a
/// deployment that named Claude and a deployment that named nothing at all.
/// That is exactly the ambiguity that let `spec_new_deep_claude` pass while
/// running an agent no case had named — the invented default and the named
/// agent coincided, so the assertion had nothing to see.
///
/// This returns `None` for the second case, which lets the spawn path refuse it.
/// A configured name this build does not know is also `None` rather than the
/// built-in: an operator who typed `--default-agent codx` asked for something,
/// and answering with Claude is the same silent substitution one level up.
fn explicitly_configured_default_agent(
    execution: &crate::config::ExecutionConfig,
) -> Option<AgentChoice> {
    let name = execution
        .default_agent
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())?;
    if AgentSoftware::from_str_flexible(name).is_none() {
        tracing::warn!(
            configured = %name,
            "execution.default-agent names an agent this build does not know; \
             a sub-session that names none of its own will be refused rather than \
             resolved to a built-in default"
        );
        return None;
    }
    Some(configured_default_agent(execution))
}

fn configured_default_agent(execution: &crate::config::ExecutionConfig) -> AgentChoice {
    let mut choice = default_agent();
    if let Some(name) = execution
        .default_agent
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        match AgentSoftware::from_str_flexible(name) {
            Some(software) => {
                choice.agent.software = software;
                choice.display_name = Some(name.to_string());
            }
            None => tracing::warn!(
                configured = %name,
                "execution.default-agent names an agent this build does not know; \
                 falling back to the built-in default"
            ),
        }
    }
    if let Some(model) = execution
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        choice.model = model.to_string();
    }
    choice
}

fn default_runtime() -> RuntimeConfig {
    RuntimeConfig {
        runtime_type: RuntimeType::Local,
        devcontainer_path: None,
        resources: None,
    }
}

pub(crate) fn validate_sub_session_role(role: &str) -> ServerResult<()> {
    if ah_rest_api_contract::workflow::SUB_SESSION_ROLES.contains(&role) {
        Ok(())
    } else {
        Err(ServerError::BadRequest(format!(
            "unsupported SDK sub-session role '{role}'"
        )))
    }
}

/// The loop state, relative to the task's workspace.
const LOOP_STATE_RELATIVE_PATH: &str = ".ah/loop-state/loop-state.json";
/// The task graph, relative to the task's workspace.
const GRAPH_RELATIVE_PATH: &str = ".ah/graph/graph.json";
/// The memory directory, relative to the task's workspace.
pub(super) const MEMORY_RELATIVE_DIRECTORY: &str = ".ah/memory";

/// Where one of a task's `.ah/` files is.
///
/// A task's `.ah/` state is workspace files that agents inside its sessions
/// edit directly (`specs/Agent-Memory.md`). Locally the workspace is on this
/// server. In a hosted deployment it is on the task's executor, and the file is
/// read and written there (`specs/Hosted-Tenant-Isolation.md` §"The server's
/// own filesystem"); the server never touches a path of its own for it.
enum TaskStateFile {
    /// On this server's disk.
    Local(LocalTaskStateFile),
    /// In the task's workspace on its executor.
    Hosted(HostedTaskStateFile),
}

/// A task-state file on this server's disk. It is reached without following a
/// link and used only as a regular file ([`WorkspaceFiles`]): sessions write in
/// the workspace too.
#[derive(Clone)]
struct LocalTaskStateFile {
    workspace: PathBuf,
    /// Relative to the workspace (below `.ah/`).
    relative: PathBuf,
    /// The most bytes it may have.
    limit: u64,
    lock_key: PathBuf,
}

impl LocalTaskStateFile {
    /// The loop state or the task graph; the limit is the one on an executor.
    fn new(workspace: PathBuf, relative: &str) -> Self {
        Self {
            lock_key: workspace.join(relative),
            workspace,
            relative: PathBuf::from(relative),
            limit: ah_executor_control_proto::workspace::MAX_WORKSPACE_READ_BYTES,
        }
    }

    /// The memory file `filename`, a valid memory file name.
    fn memory(workspace: PathBuf, filename: &str) -> Self {
        Self {
            limit: MEMORY_FILE_LIMIT_BYTES,
            ..Self::new(workspace, &memory_relative_path(filename))
        }
    }

    /// Its content; `None` when it does not exist.
    async fn read(&self) -> std::io::Result<Option<Vec<u8>>> {
        let file = self.clone();
        crate::workspace_files::blocking(move || file.read_blocking()).await
    }

    fn read_blocking(&self) -> std::io::Result<Option<Vec<u8>>> {
        let content = WorkspaceFiles::open(&self.workspace)
            .and_then(|files| files.read(&self.relative, self.limit, Links::Refused, |_| true));
        match content {
            Ok(content) => Ok(Some(content)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Replace it at once, or make it and the folders it lies in.
    async fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.len() as u64 > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                format!("more than {} bytes", self.limit),
            ));
        }
        let (file, bytes) = (self.clone(), bytes.to_vec());
        crate::workspace_files::blocking(move || {
            WorkspaceFiles::open_or_make(&file.workspace)?.write(&file.relative, &bytes)
        })
        .await
    }
}

/// The answer for a file of the task that could not be read or written.
fn task_file_error(what: &str, err: &std::io::Error) -> ServerError {
    let text = format!("{what}: {err}");
    if err.kind() == std::io::ErrorKind::FileTooLarge {
        ServerError::PayloadTooLarge(text)
    } else {
        ServerError::Internal(text)
    }
}

/// A task-state file on the task's executor.
struct HostedTaskStateFile {
    workspace: crate::hosted_workspace::HostedWorkspace,
    /// Relative to the task's workspace (below `.ah/`).
    path: String,
    /// The in-process serialization key: per organization, task and file.
    /// Never a path that exists anywhere; the executor's compare-and-set is
    /// what makes concurrent writers on other replicas safe.
    lock_key: PathBuf,
}

impl TaskStateFile {
    /// The key [`loop_state_lock`] serializes this file's writers by.
    fn lock_key(&self) -> &FsPath {
        match self {
            TaskStateFile::Local(local) => &local.lock_key,
            TaskStateFile::Hosted(hosted) => &hosted.lock_key,
        }
    }
}

/// The task-state file `relative` of a hosted `task`, on the task's executor.
async fn hosted_task_state_file(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task: &ah_local_db::TaskRecord,
    relative: &str,
) -> ServerResult<TaskStateFile> {
    let workspace =
        crate::hosted_workspace::HostedWorkspace::for_task(state, tenant_ctx, task).await?;
    Ok(TaskStateFile::Hosted(HostedTaskStateFile {
        workspace,
        path: relative.to_string(),
        lock_key: PathBuf::from(format!(
            "hosted-task-state:{}:{}:{relative}",
            tenant_ctx.org_id().as_str(),
            task.id.0
        )),
    }))
}

/// A hosted task-state file's content (`None` when absent) and what a
/// compare-and-set write of it must expect.
async fn read_hosted_task_state(
    hosted: &HostedTaskStateFile,
) -> ServerResult<(
    Option<Vec<u8>>,
    ah_executor_control_proto::WorkspaceExpectation,
)> {
    let file = hosted
        .workspace
        .read(
            ah_executor_control_proto::WorkspaceScope::TaskState,
            &hosted.path,
            ah_executor_control_proto::workspace::MAX_WORKSPACE_READ_BYTES,
        )
        .await?;
    Ok(match file {
        Some(file) => {
            let hash = blake3::hash(&file.bytes).to_hex().to_string();
            (
                Some(file.bytes),
                ah_executor_control_proto::WorkspaceExpectation::Blake3 { hash },
            )
        }
        None => (
            None,
            ah_executor_control_proto::WorkspaceExpectation::Absent,
        ),
    })
}

/// One admission into a task's spend envelope, still held.
///
/// The locks are the point. Admission reads a budget snapshot and then
/// creates the session that snapshot admitted, and those two steps must not
/// interleave with another caller's, in this server process or in another one
/// serving the same task or organization. So the task's and then the
/// organization's admission locks are taken first
/// ([`crate::spend_admission::AdmissionLocks`]: on PostgreSQL the database's
/// advisory locks) and released when this value is dropped, which the caller
/// arranges by keeping it alive until the session row is committed
/// (`Task-Orchestration-SDK.md` §"Spend budget").
///
/// Spend is DERIVED rather than booked (see [`crate::budget`]): the admitted
/// session's row is the reservation, so the next admission, reading after the
/// locks are released, counts it.
pub(crate) struct TaskAdmission {
    /// The task's and the organization's admission locks. Dropped when the
    /// caller drops the admission. Never read.
    _locks: crate::spend_admission::AdmissionLocks,
    /// The task's sessions as admission read them, under the lock.
    ///
    /// Handed back rather than re-fetched because the caller needs the same
    /// list to pick a template from, and a second read outside the lock would
    /// be a different list.
    pub(crate) existing: Vec<Session>,
    /// The task's budget as admission read it, under the lock: what a child's
    /// execution contract is carved from.
    pub(crate) budget: crate::budget::BudgetSnapshot,
}

/// Admit work into a task's envelope: the admission locks, then the ceiling.
///
/// **Every route that starts work inside a task goes through here.** M17 and
/// M27 built this for `create_sub_session`, and `spawnSession` and the graph
/// scheduler both entered through it — but `POST /sessions/{id}/branch` did
/// not, so from the moment M34 routed reviewer creation onto that endpoint the
/// ceiling was enforced for spawned work and silently not enforced for branched
/// work. M35 makes the check a function two callers share rather than a block
/// one caller happens to contain: a third route that starts work is then a
/// missing call anyone can see, not an absent property nobody can.
///
/// ADMISSION IS CHECKED BEFORE WORK STARTS, not after. A session that gets past
/// this is admitted for its whole reservation and runs to completion — the
/// failure mode is "the next thing did not start", never "the thing that was
/// running got killed halfway", because a half-finished implementation session
/// is worse than none: someone has to work out which half.
/// `Task-Orchestration-SDK.md` §"Spend budget".
pub(crate) async fn admit_into_task_envelope(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    role: &str,
    model: &str,
    what: &str,
) -> ServerResult<TaskAdmission> {
    validate_sub_session_role(role)?;
    admit_sub_session_in_task(
        state,
        tenant_ctx,
        task_id,
        role,
        model,
        &format!("a '{role}' {what}"),
    )
    .await
}

/// Admit a sub-session of `role` on `model` into `task_id`: first against the
/// task's own ceiling ([`check_task_ceiling`]), then against every
/// hierarchical cap of its organization, team, role and campaign, counting the
/// reservations of the organization's in-flight sub-sessions
/// (`specs/Spend-Circuit-Breakers.md` §"Boundary 2").
///
/// ADMISSION IS SERIALIZED PER TASK, and by locks the budget owns (M27, M9).
/// The task's and then the organization's admission locks are taken before
/// either check reads anything and are held across both, so two racing spawns
/// see one another's reservation whichever server process receives them
/// (`Task-Orchestration-SDK.md` §"Spend budget"). M17 got this property for
/// free on the graph path, because `advance_graph` runs under
/// `loop_state_lock`, and not at all on `spawnSession`; inheriting it from
/// loop-state meant nothing would have noticed if that lock moved. An
/// in-process lock alone (M27) still let two server processes each admit
/// against the same snapshot (M9).
///
/// A refusal from either check drops the locks and admits nothing: no session
/// is created and none is stopped to make room.
pub(crate) async fn admit_sub_session_in_task(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    role: &str,
    model: &str,
    what: &str,
) -> ServerResult<TaskAdmission> {
    // Where the work lands. Read before the locks: it names the organization
    // whose lock is taken, and nothing an admission records changes it.
    let target = crate::spend_dispatch::task_target(state, tenant_ctx, task_id).await?;
    let locks =
        crate::spend_admission::AdmissionLocks::take(state, &target.org_id, Some(task_id)).await?;
    // The reservation in the ceiling's unit. Under a usd ceiling it is priced
    // at the session's model, and a model the price table does not price is
    // REFUSED (EP14): its spend could not be bounded, and a blended rate
    // invented to admit it would report a figure nobody could reconcile.
    let (existing, budget) = check_task_ceiling(
        state,
        tenant_ctx,
        task_id,
        |unit| crate::budget::role_estimate(unit, role, model),
        what,
    )
    .await?;
    // A role's or the organization's caps are shared with every other
    // campaign, whose in-flight work is counted.
    let read = crate::spend_dispatch::read_scope(state, tenant_ctx, &target, &existing).await?;
    crate::spend_dispatch::admit_dispatch(
        state,
        &target,
        &read.in_flight,
        &crate::spend_dispatch::DispatchRequest::session(role, model),
    )
    .await?;
    Ok(TaskAdmission {
        _locks: locks,
        existing,
        budget,
    })
}

/// The task's own ceiling check of an admission: the task's sessions and its
/// budget snapshot as read now, or the refusal when the reservation does not
/// fit. The caller holds the task's admission lock
/// ([`admit_sub_session_in_task`]).
///
/// `estimate` maps the ceiling's unit (known only once the snapshot is read)
/// to the reservation in that unit, or to the refusal text for work whose
/// spend cannot be bounded in it.
async fn check_task_ceiling(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    estimate: impl FnOnce(crate::budget::BudgetUnit) -> Result<f64, String>,
    what: &str,
) -> ServerResult<(Vec<Session>, crate::budget::BudgetSnapshot)> {
    let existing = task_sessions(state, tenant_ctx, task_id).await?;
    let budget = task_budget_snapshot_for(state, &existing).await?;
    // The reservation in the ceiling's unit, decided by the caller (see
    // `estimate`).
    let required = estimate(budget.unit).map_err(ServerError::BadRequest)?;
    if !budget.admits(required) {
        return Err(ServerError::BudgetExhausted(Box::new(
            budget.refuse(required, what),
        )));
    }
    Ok((existing, budget))
}

/// The agent a session will run, and the tier that chose it (if any).
pub(crate) struct AgentResolution {
    pub(crate) agent: AgentChoice,
    /// The caller's own word, normalized. Recorded as a label so the SDK's
    /// session views can withhold the agent behind it.
    pub(crate) tier: Option<String>,
}

/// Decide which agent a session admitted into a task's envelope runs.
///
/// **The M22 mechanism, extended to every admitting route (M35).** The rule is
/// that a site which resolves an agent by falling back must fail loudly, and
/// there is exactly one way this can answer without someone having named
/// something: `inherit`.
///
/// `inherit` is therefore a decision the CALLER makes and states:
///
/// - `spawnSession` passes the task's own first session, because the task named
///   its agent at creation and a sub-session of that task is that task's work.
/// - `branchSession` passes `None`. A branch's parent is a session that happens
///   to be a valid fork point; it is not a statement about what the branched
///   work should run. Inheriting there is a default wearing a different name —
///   a loop whose `--agent` differed from its task's would silently review as
///   the TASK's agent, with nothing in any assertion able to see it.
///
/// The agent is answered with the settings it was named or stored with. An
/// agent taken from a Manager's task can carry the Manager's own launch
/// settings, which the caller takes out: `spawnSession` drops them, a branch
/// refuses to lose a variable they configure.
///
/// When nothing names an agent and nothing may be inherited, the DEPLOYMENT's
/// `execution.default-agent` answers if an operator configured one (that is a
/// name someone wrote down, not a silent default) and otherwise this REFUSES.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_envelope_agent(
    state: &AppState,
    task_id: &str,
    named: Option<&SubSessionAgent>,
    tier: Option<&str>,
    inherit: Option<&AgentChoice>,
    what: &str,
    route: &str,
) -> ServerResult<AgentResolution> {
    let fallback_agent = configured_default_agent(&state.config.execution);
    // A caller may name a tier OR an agent, never both: they are two answers to
    // one question, and picking a winner would mean one of the two callers
    // silently got something else. The tier is the safe form and the direct
    // name is the legacy one, so the collision is refused rather than ranked.
    if tier.is_some() && named.is_some() {
        return Err(ServerError::BadRequest(format!(
            "a {what} names either a tier or an agent, not both: a tier is resolved \
             through the task's agents[] and naming an agent beside it would decide which \
             of the two the server ignored"
        )));
    }
    let tier = tier.map(|tier| tier.trim().to_string()).filter(|tier| !tier.is_empty());
    let tier_agent = match tier.as_deref() {
        None => None,
        Some(tier) => match state.placements.resolve_tier(task_id, tier) {
            crate::placement::TierResolution::Resolved(choice) => Some(*choice),
            // The task declared no tiers, so every tier resolves to its own
            // agent — which is what keeps a task written before M19 working
            // unchanged, and why the API shape does not change the day a
            // second agent is added.
            crate::placement::TierResolution::NoTiersDeclared => None,
            // NOT a fallback to the most capable agent. That would be a
            // privilege escalation with a friendly name: a prompt-injected
            // Manager would only have to misspell a tier to be handed the best
            // model the task can reach.
            crate::placement::TierResolution::Unknown { declared } => {
                return Err(ServerError::BadRequest(format!(
                    "this task declares no tier '{tier}'. Declared tiers: [{}]. An unknown \
                     tier is refused rather than resolved to the most capable agent",
                    declared.join(", ")
                )));
            }
        },
    };
    let agent = match named {
        Some(named) => named.resolve(&fallback_agent).ok_or_else(|| {
            ServerError::BadRequest(format!(
                "{what} names an unknown agent: {}",
                named.as_written()
            ))
        })?,
        None if tier_agent.is_some() => tier_agent.clone().expect("checked above"),
        None => match inherit {
            Some(inherited) => inherited.clone(),
            // Nothing named an agent — not the request, not a tier, not the
            // task. This is the mechanism M14 and M22 are both about, and it is
            // REFUSED here rather than warned about.
            //
            // A warning was the previous answer, and a warning is what a silent
            // default looks like from the inside: the campaign ran, every
            // assertion about the documents passed, and the only trace that it
            // had run an agent nobody named was a line in the daemon's log that
            // no test reads. Correcting the call sites is what M14 did, and the
            // class came back within one milestone in a path M14 had not swept.
            // So the answer moves from the call sites to the mechanism.
            //
            // The DEPLOYMENT's default is still honoured, because it is not a
            // silent one: `execution.default-agent` is a name an operator wrote
            // down, documented in `specs/Configuration.md` as "the
            // default agent to use when not specified in the task creation
            // request". What is removed is the invented fallback beneath it —
            // the hardcoded Claude of [`default_agent`], which no operator ever
            // chose and which four of five `spec_new_deep_*` matrix cases were
            // silently running.
            None => match explicitly_configured_default_agent(&state.config.execution) {
                Some(configured) => configured,
                None => {
                    return Err(ServerError::BadRequest(format!(
                        "this {what} names no agent: not in the request (`agent`), not \
                         through a tier, and nothing may be inherited for it in task \
                         '{task_id}'. Name the agent in the {route} request, or configure \
                         `execution.default-agent` for this deployment. Refusing is deliberate: \
                         resolving an unnamed agent to a built-in default runs a whole campaign \
                         as an agent nobody chose, which is the defect this refusal replaces"
                    )));
                }
            },
        },
    };
    Ok(AgentResolution { agent, tier })
}

fn loop_state_lock(path: &FsPath) -> ServerResult<Arc<AsyncMutex<()>>> {
    let registry = LOOP_STATE_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = registry
        .lock()
        .map_err(|_| ServerError::Internal("loop-state lock registry poisoned".to_string()))?;
    Ok(Arc::clone(
        guard.entry(path.to_path_buf()).or_insert_with(|| Arc::new(AsyncMutex::new(()))),
    ))
}

async fn loop_state_path(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<TaskStateFile> {
    let task = task_record(state, tenant_ctx, task_id).await?;
    if crate::hosted_workspace::served_by_executors(state) {
        return hosted_task_state_file(state, tenant_ctx, &task, LOOP_STATE_RELATIVE_PATH).await;
    }
    Ok(TaskStateFile::Local(LocalTaskStateFile::new(
        task_workspace(&state.config, &task, task_id)?,
        LOOP_STATE_RELATIVE_PATH,
    )))
}

/// A hosted task's loop state: the document (`{}` when absent), its ETag, and
/// what a compare-and-set write of it must expect.
async fn read_hosted_loop_state(
    hosted: &HostedTaskStateFile,
) -> ServerResult<(
    Value,
    String,
    ah_executor_control_proto::WorkspaceExpectation,
)> {
    let (bytes, expectation) = read_hosted_task_state(hosted).await?;
    let bytes = bytes.unwrap_or_else(|| b"{}".to_vec());
    let state_json = serde_json::from_slice(&bytes)
        .map_err(|err| ServerError::BadRequest(format!("loop-state is not valid JSON: {err}")))?;
    Ok((state_json, etag_for_bytes(&bytes), expectation))
}

async fn read_local_loop_state(file: &LocalTaskStateFile) -> ServerResult<(Value, String)> {
    let bytes = file
        .read()
        .await
        .map_err(|err| task_file_error("failed to read loop-state", &err))?
        .unwrap_or_else(|| b"{}".to_vec());
    let state_json = serde_json::from_slice(&bytes)
        .map_err(|err| ServerError::BadRequest(format!("loop-state is not valid JSON: {err}")))?;
    Ok((state_json, etag_for_bytes(&bytes)))
}

fn etag_for_bytes(bytes: &[u8]) -> String {
    format!("\"{}\"", blake3::hash(bytes).to_hex())
}

fn validate_milestone_entry_type(entry_type: &str) -> ServerResult<()> {
    match entry_type {
        "deliverable_marked_done"
        | "milestone_started"
        | "milestone_completed"
        | "manager_note"
        | "supervisor_decision" => Ok(()),
        _ => Err(ServerError::BadRequest(format!(
            "unsupported milestone entry type '{entry_type}'"
        ))),
    }
}

/// Insert `entry` under `milestone_id` in the milestone file of the workspace
/// at `workspace` on this machine, and return that file relative to the
/// workspace: the blocking body of [`append_milestone_entry`].
///
/// A local server runs it on its own workspace; a hosted executor runs it on
/// the task's workspace on its disk
/// ([`ah_executor_control_proto::WorkspaceOp::AppendMilestoneEntry`]).
pub fn append_milestone_entry_in_workspace(
    workspace: &FsPath,
    milestone_id: &str,
    entry: &str,
) -> ServerResult<String> {
    let files = WorkspaceFiles::open(workspace).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => no_milestone_file(),
        _ => ServerError::Internal(format!(
            "failed to open workspace '{}': {err}",
            workspace.display()
        )),
    })?;
    let file = find_milestone_file(&files, milestone_id)?;
    insert_milestone_entry(&files, &file, milestone_id, entry)?;
    Ok(file.to_string_lossy().to_string())
}

fn no_milestone_file() -> ServerError {
    ServerError::NotFound("no .milestones.org file found for task".to_string())
}

/// The content of the milestone file `file` for an append, which takes no link:
/// what it reads goes back into the file.
fn read_milestone_file(files: &WorkspaceFiles, file: &FsPath) -> std::io::Result<Vec<u8>> {
    files.read(file, MILESTONE_FILE_LIMIT, Links::Refused, |name| {
        name.ends_with(MILESTONE_FILE_SUFFIX)
    })
}

/// The milestone file that has `milestone_id`, else the first one, relative to
/// the workspace. An entry is written to it, so a link is none.
fn find_milestone_file(files: &WorkspaceFiles, milestone_id: &str) -> ServerResult<PathBuf> {
    let found = files
        .find(
            Links::Refused,
            |name| name.starts_with('.'),
            |name| name.ends_with(MILESTONE_FILE_SUFFIX),
        )
        .map_err(|err| {
            ServerError::Internal(format!("failed to look for milestone files: {err}"))
        })?;
    let heading = format!("** {milestone_id}:");
    let mut first = None;
    let mut unread = None;
    for candidate in &found.files {
        match read_milestone_file(files, candidate) {
            Ok(content) => {
                let named = String::from_utf8_lossy(&content).contains(&heading);
                if named {
                    return Ok(candidate.clone());
                }
                first = first.or(Some(candidate));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => unread = unread.or(Some((candidate, err))),
        }
    }
    // The milestone can be in what was not read: then no other file gets it.
    if let Some((candidate, err)) = unread {
        let what = format!("failed to read milestone file '{}'", candidate.display());
        return Err(task_file_error(&what, &err));
    }
    if !found.complete {
        return Err(ServerError::Internal(format!(
            "no milestone file read has '{milestone_id}', and not every folder could be read"
        )));
    }
    first.cloned().ok_or_else(no_milestone_file)
}

fn format_milestone_entry(request: &AppendMilestoneEntryRequest) -> ServerResult<String> {
    let payload = serde_json::to_string(&request.payload)
        .map_err(|err| ServerError::BadRequest(format!("invalid milestone payload: {err}")))?;
    Ok(format!(
        "\n*** SDK Entry {}\n    - type: {}\n      milestone_id: {}\n      timestamp: {}\n      payload: {}\n",
        chrono::Utc::now().to_rfc3339(),
        request.entry_type,
        request.milestone_id,
        chrono::Utc::now().to_rfc3339(),
        payload,
    ))
}

fn insert_milestone_entry(
    files: &WorkspaceFiles,
    file: &FsPath,
    milestone_id: &str,
    entry: &str,
) -> ServerResult<()> {
    let too_large = || {
        ServerError::PayloadTooLarge(format!(
            "milestone file '{}' would be over the limit of {MILESTONE_FILE_LIMIT} bytes",
            file.display()
        ))
    };
    let content = read_milestone_file(files, file)
        .and_then(|content| {
            String::from_utf8(content)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
        })
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::FileTooLarge => too_large(),
            _ => ServerError::Internal(format!(
                "failed to read milestone file '{}': {err}",
                file.display()
            )),
        })?;
    let heading = format!("** {milestone_id}:");
    let new_content = if let Some(start) = content.find(&heading) {
        let after_heading = start + heading.len();
        let next = content[after_heading..]
            .find("\n** ")
            .map(|idx| after_heading + idx)
            .unwrap_or(content.len());
        let mut output = String::with_capacity(content.len() + entry.len());
        output.push_str(&content[..next]);
        output.push_str(entry);
        output.push_str(&content[next..]);
        output
    } else {
        let mut output = content;
        if !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(entry);
        output
    };
    if new_content.len() as u64 > MILESTONE_FILE_LIMIT {
        return Err(too_large());
    }
    files.write(file, new_content.as_bytes()).map_err(|err| {
        ServerError::Internal(format!(
            "failed to append milestone entry to '{}': {err}",
            file.display()
        ))
    })
}

/// The task's workspace on its executor, for its memory files (a hosted
/// deployment).
async fn hosted_memory_workspace(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<crate::hosted_workspace::HostedWorkspace> {
    let task = task_record(state, tenant_ctx, task_id).await?;
    crate::hosted_workspace::HostedWorkspace::for_task(state, tenant_ctx, &task).await
}

/// The relative path of a memory file in the task's workspace.
fn memory_relative_path(filename: &str) -> String {
    format!("{MEMORY_RELATIVE_DIRECTORY}/{filename}")
}

/// [`enforce_memory_size`] for a memory file on the task's executor: the file
/// limit for `new_size`, and the workspace limit counting every other memory
/// file the executor lists.
async fn enforce_hosted_memory_size(
    workspace: &crate::hosted_workspace::HostedWorkspace,
    filename: &str,
    new_size: u64,
) -> ServerResult<()> {
    if new_size > MEMORY_FILE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "memory file exceeds {} bytes",
            MEMORY_FILE_LIMIT_BYTES
        )));
    }
    let exclude = memory_relative_path(filename);
    let total_without_current: u64 = workspace
        .list(
            ah_executor_control_proto::WorkspaceScope::TaskState,
            MEMORY_RELATIVE_DIRECTORY,
            1,
            ah_executor_control_proto::workspace::MAX_WORKSPACE_LIST_ENTRIES,
        )
        .await?
        .unwrap_or_default()
        .iter()
        .filter(|entry| {
            entry.kind == ah_executor_control_proto::WorkspaceEntryKind::File
                && entry.path != exclude
        })
        .map(|entry| entry.size)
        .sum();
    if total_without_current + new_size > MEMORY_WORKSPACE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "memory workspace exceeds {} bytes",
            MEMORY_WORKSPACE_LIMIT_BYTES
        )));
    }
    Ok(())
}

/// The memory file `filename` of the task on this server's disk.
async fn local_memory_file(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    filename: &str,
) -> ServerResult<LocalTaskStateFile> {
    validate_memory_filename(filename)?;
    let task = task_record(state, tenant_ctx, task_id).await?;
    let workspace = task_workspace(&state.config, &task, task_id)?;
    Ok(LocalTaskStateFile::memory(workspace, filename))
}

fn validate_memory_filename(filename: &str) -> ServerResult<()> {
    if !is_valid_memory_filename(filename) {
        return Err(ServerError::BadRequest(format!(
            "memory filename '{filename}' must match ^[a-z0-9][a-z0-9-]{{0,62}}\\.md$"
        )));
    }
    Ok(())
}

fn is_valid_memory_filename(filename: &str) -> bool {
    let Some(stem) = filename.strip_suffix(".md") else {
        return false;
    };
    if stem.is_empty() || stem.len() > 63 {
        return false;
    }
    let mut chars = stem.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

/// The file limit for `new_size` bytes in the memory file `filename`, and the
/// workspace limit together with every other file beside it.
async fn enforce_memory_size(
    workspace: &FsPath,
    filename: &str,
    new_size: u64,
) -> ServerResult<()> {
    if new_size > MEMORY_FILE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "memory file exceeds {} bytes",
            MEMORY_FILE_LIMIT_BYTES
        )));
    }
    let workspace = workspace.to_path_buf();
    let files = crate::workspace_files::blocking(move || list_memory_files(&workspace))
        .await
        .map_err(|err| task_file_error("failed to read memory directory", &err))?;
    let total_without_current: u64 = files
        .iter()
        .filter(|(name, _)| name.to_str() != Some(filename))
        .map(|(_, size)| size)
        .sum();
    if total_without_current + new_size > MEMORY_WORKSPACE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "memory workspace exceeds {} bytes",
            MEMORY_WORKSPACE_LIMIT_BYTES
        )));
    }
    Ok(())
}

/// The files in the memory folder of the workspace on this server's disk, with
/// their sizes; none when there is no such folder.
fn list_memory_files(workspace: &FsPath) -> std::io::Result<Vec<(std::ffi::OsString, u64)>> {
    match WorkspaceFiles::open(workspace)
        .and_then(|files| files.list(FsPath::new(MEMORY_RELATIVE_DIRECTORY)))
    {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        files => files,
    }
}

fn snippet_around(content: &str, byte_idx: usize, query_len: usize) -> String {
    let start = content[..byte_idx].char_indices().rev().nth(80).map_or(0, |(idx, _)| idx);
    let end_seed = byte_idx.saturating_add(query_len);
    let end = content[end_seed..]
        .char_indices()
        .nth(80)
        .map_or(content.len(), |(idx, _)| end_seed + idx);
    content[start..end].trim().to_string()
}

fn parse_urgency(value: &str) -> ServerResult<Urgency> {
    match value {
        "low" => Ok(Urgency::Low),
        "medium" | "normal" => Ok(Urgency::Normal),
        "high" => Ok(Urgency::High),
        "critical" => Ok(Urgency::Critical),
        other => Err(ServerError::BadRequest(format!(
            "unsupported notification urgency '{other}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::DatabaseSessionStore;
    use ah_local_db::{CreateTaskParams, models::SessionStore as DbSessionStore};
    use ah_process_output::ReliableOutput;

    /// An entry goes into a milestone file of the workspace, whatever else has
    /// such a name: links that lead out, to a file or a folder, and a pipe.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_milestone_entry_goes_into_a_file_of_the_workspace() {
        use std::os::unix::fs::symlink;
        const PLAN: &str = "* Plan\n** M1: First\nbody\n** M2: Second\n";
        const OUTSIDE: &str = "* Outside\n** M3: Elsewhere\n";
        let folder = tempfile::tempdir().expect("folder");
        let workspace = folder.path().join("workspace");
        let outside = folder.path().join("outside");
        std::fs::create_dir_all(workspace.join("plans")).expect("workspace");
        std::fs::create_dir(&outside).expect("outside");
        let foreign = outside.join("foreign.milestones.org");
        std::fs::write(&foreign, OUTSIDE).expect("foreign plan");
        symlink(&foreign, workspace.join("a.milestones.org")).expect("file link");
        symlink(&outside, workspace.join("b")).expect("folder link");
        let pipe = workspace.join("c.milestones.org");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status().expect("mkfifo");
        assert!(made.success());
        let append = |id: &str| append_milestone_entry_in_workspace(&workspace, id, "\n*** note\n");

        // Without a file of its own the workspace has none.
        assert!(matches!(append("M3"), Err(ServerError::NotFound(_))));

        let own = workspace.join("plans").join("own.milestones.org");
        std::fs::write(&own, PLAN).expect("own plan");
        // A name beside it that is easy to guess is no way out either.
        let beside = own.with_extension("tmp.ah-sdk-write");
        symlink(&foreign, &beside).expect("link beside");
        assert_eq!(append("M1").expect("append"), "plans/own.milestones.org");
        assert_eq!(
            std::fs::read_to_string(&own).expect("own plan"),
            "* Plan\n** M1: First\nbody\n*** note\n\n** M2: Second\n"
        );
        // M3 is only in the file outside: the entry goes into the own one.
        assert_eq!(append("M3").expect("append"), "plans/own.milestones.org");
        assert_eq!(std::fs::read_to_string(&foreign).expect("foreign"), OUTSIDE);
        let names = std::fs::read_dir(workspace.join("plans")).expect("plans").count();
        assert_eq!(names, 2, "a temporary file stayed");

        // Nor is a link to a file inside written through.
        std::fs::create_dir(workspace.join(".kept")).expect("folder that is not searched");
        let protected = workspace.join(".kept").join("plan.milestones.org");
        std::fs::write(&protected, "** M4: Kept\n").expect("protected file");
        std::fs::remove_file(workspace.join("a.milestones.org")).expect("remove link");
        symlink(&protected, workspace.join("a.milestones.org")).expect("link inside");
        assert_eq!(append("M4").expect("append"), "plans/own.milestones.org");
        assert_eq!(
            std::fs::read_to_string(&protected).expect("kept"),
            "** M4: Kept\n"
        );

        // Nor when the link takes the file's place after the search.
        let files = WorkspaceFiles::open(&workspace).expect("workspace");
        let swapped = FsPath::new("a.milestones.org");
        assert!(read_milestone_file(&files, swapped).is_err());
        assert!(insert_milestone_entry(&files, swapped, "M4", "entry").is_err());
        assert!(workspace.join(swapped).is_symlink());

        // Without a workspace there is no milestone file.
        for missing in [workspace.join("none"), own.clone()] {
            let answer = append_milestone_entry_in_workspace(&missing, "M1", "entry");
            assert!(matches!(answer, Err(ServerError::NotFound(_))));
        }

        let full = vec![b'x'; MILESTONE_FILE_LIMIT as usize];
        std::fs::write(&own, &full).expect("full plan");
        assert!(matches!(append("M1"), Err(ServerError::PayloadTooLarge(_))));
        assert_eq!(std::fs::read(&own).expect("own plan"), full);
    }

    /// What a search could not read can hold the milestone: no other file gets
    /// its entry then.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn an_entry_does_not_go_into_another_file_when_one_was_not_read() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("folder");
        let workspace = temp.path();
        let plan = workspace.join("b.milestones.org");
        std::fs::write(&plan, "** M1: First\n").expect("plan");
        let closed = workspace.join("closed");
        std::fs::create_dir(&closed).expect("folder");
        let append = |id: &str| append_milestone_entry_in_workspace(workspace, id, "note\n");
        let mode = |mode| std::fs::set_permissions(&closed, PermissionsExt::from_mode(mode));
        mode(0o000).expect("close");
        // A process that may read everything (root) reads it still.
        if std::fs::read_dir(&closed).is_err() {
            assert!(matches!(append("M2"), Err(ServerError::Internal(_))));
            assert_eq!(append("M1").expect("named"), "b.milestones.org");
        }
        mode(0o700).expect("open");
        // A milestone file that is not used.
        let elsewhere = tempfile::tempdir_in(workspace.parent().expect("parent")).expect("folder");
        let kept = elsewhere.path().join("kept");
        std::fs::write(&kept, "** M3: Kept\n").expect("file");
        std::fs::hard_link(&kept, workspace.join("a.milestones.org")).expect("shared file");
        let before = std::fs::read_to_string(&plan).expect("plan");
        for id in ["M2", "M3"] {
            assert!(matches!(append(id), Err(ServerError::Internal(_))), "{id}");
        }
        assert_eq!(std::fs::read_to_string(&plan).expect("plan"), before);
        assert_eq!(
            std::fs::read_to_string(&kept).expect("kept"),
            "** M3: Kept\n"
        );
        assert_eq!(append("M1").expect("named"), "b.milestones.org");
        std::fs::remove_file(workspace.join("a.milestones.org")).expect("remove");
        assert_eq!(append("M2").expect("the first one"), "b.milestones.org");
    }

    /// Loop state, task graph and memory files are regular files of the
    /// workspace that no link leads to, whatever a session has put there.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn task_state_files_stay_in_the_workspace() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().expect("folder");
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).expect("folder");
        for (index, relative) in [
            LOOP_STATE_RELATIVE_PATH,
            GRAPH_RELATIVE_PATH,
            ".ah/memory/notes.md",
        ]
        .into_iter()
        .enumerate()
        {
            let workspace = temp.path().join(format!("workspace-{index}"));
            let file = LocalTaskStateFile::new(workspace.clone(), relative);
            let path = workspace.join(relative);
            let folder = path.parent().expect("folder");
            assert_eq!(file.read().await.expect("nothing yet"), None);
            file.write(b"one").await.expect("make it");
            assert_eq!(
                file.read().await.expect("read").as_deref(),
                Some(&b"one"[..])
            );
            std::fs::set_permissions(&path, PermissionsExt::from_mode(0o640)).expect("mode");

            let kept = outside.join("kept");
            std::fs::write(&kept, "kept").expect("file outside");
            let inside = workspace.join("inside");
            std::fs::write(&inside, "kept").expect("file inside");
            // Names beside it that a session can guess.
            for name in ["tmp.ah-sdk-write", "tmp"] {
                symlink(&kept, path.with_extension(name)).expect("link beside it");
            }
            file.write(b"two").await.expect("replace it");
            let mode = std::fs::metadata(&path).expect("file").permissions().mode();
            assert_eq!(mode & 0o777, 0o640, "{relative}: the permissions changed");

            for target in [&kept, &inside, &outside.join("none")] {
                std::fs::remove_file(&path).expect("remove");
                symlink(target, &path).expect("link");
                assert!(
                    file.read().await.is_err(),
                    "{relative}: read through a link"
                );
                assert!(file.write(b"three").await.is_err(), "{relative}");
                assert!(path.is_symlink());
            }
            std::fs::remove_file(&path).expect("remove");
            std::fs::hard_link(&kept, &path).expect("shared file");
            assert!(
                file.read().await.is_err(),
                "{relative}: a shared file was read"
            );
            std::fs::remove_file(&path).expect("remove");

            // A folder on the way.
            std::fs::rename(folder, workspace.join("moved")).expect("move the folder");
            symlink(&outside, folder).expect("link to a folder");
            assert!(file.write(b"four").await.is_err(), "{relative}");
            std::fs::write(outside.join(path.file_name().expect("name")), "kept").expect("file");
            assert!(
                file.read().await.is_err(),
                "{relative}: read through a folder"
            );
            let names = std::fs::read_dir(&outside).expect("outside").count();
            assert_eq!(names, 2, "{relative}: something was made outside");
            for name in [path.file_name().expect("name"), "kept".as_ref()] {
                let content = std::fs::read_to_string(outside.join(name)).expect("file");
                assert_eq!(content, "kept", "{relative}");
            }
            assert_eq!(std::fs::read_to_string(&inside).expect("inside"), "kept");
            std::fs::remove_file(outside.join(path.file_name().expect("name"))).expect("remove");
        }
    }

    /// The memory folder's size counts its regular files, and a search reads
    /// those only.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn memory_folder_is_read_without_links() {
        let temp = tempfile::tempdir().expect("folder");
        let workspace = temp.path().join("workspace");
        let search = |query: &str| {
            let (workspace, query) = (workspace.clone(), query.to_string());
            async move {
                let len = query.len();
                let found = search_memory_files(workspace, query, len).await.expect("search");
                found.into_iter().map(|found| found.filename).collect::<Vec<_>>()
            }
        };
        assert!(search("word").await.is_empty(), "no workspace");
        enforce_memory_size(&workspace, "notes.md", 1).await.expect("no workspace");
        let file = LocalTaskStateFile::memory(workspace.clone(), "notes.md");
        file.write(b"a Word").await.expect("write");
        assert_eq!(search("word").await, ["notes.md"]);
        let outside = temp.path().join("outside.md");
        std::fs::write(&outside, "a word").expect("file outside");
        std::fs::File::options()
            .write(true)
            .open(&outside)
            .and_then(|file| file.set_len(MEMORY_WORKSPACE_LIMIT_BYTES))
            .expect("a large file");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, workspace.join(".ah/memory/linked.md")).expect("link");
        assert_eq!(search("word").await, ["notes.md"]);
        enforce_memory_size(&workspace, "notes.md", 1)
            .await
            .expect("a link has no size");
        let large = vec![b'x'; MEMORY_FILE_LIMIT_BYTES as usize + 1];
        let error = file.write(&large).await.expect_err("too large");
        assert!(matches!(
            task_file_error("write", &error),
            ServerError::PayloadTooLarge(_)
        ));
        // The file itself does not count, every other one does.
        let other = workspace.join(".ah/memory/other.txt");
        std::fs::rename(&outside, &other).expect("move");
        let resize = |size| std::fs::File::options().write(true).open(&other)?.set_len(size);
        resize(MEMORY_WORKSPACE_LIMIT_BYTES - 1).expect("resize");
        enforce_memory_size(&workspace, "notes.md", 1).await.expect("just enough");
        resize(MEMORY_WORKSPACE_LIMIT_BYTES).expect("resize");
        assert!(matches!(
            enforce_memory_size(&workspace, "notes.md", 1).await,
            Err(ServerError::PayloadTooLarge(_))
        ));
    }

    /// A sub-session may name its agent with the ONE WORD a loop has.
    ///
    /// `ah implement --agent codex` knows a name, not a version, a model, a
    /// display name and a settings map. Requiring the full `AgentChoice` is
    /// what left the field unused in practice, so every phase ran the default
    /// agent whatever the operator asked for.
    #[test]
    #[serial_test::parallel(env)]
    fn a_sub_session_may_name_its_agent_by_name_or_by_full_choice() {
        let by_name: SubSessionAgent =
            serde_json::from_value(serde_json::json!("codex")).expect("a bare name deserializes");
        let resolved = by_name.resolve(&default_agent()).expect("`codex` is a supported agent");
        assert_eq!(resolved.agent.software, AgentSoftware::Codex);
        assert_eq!(resolved.display_name.as_deref(), Some("codex"));

        // The object form keeps working: a caller that already assembled a full
        // choice must not be broken by the name shorthand being added beside it.
        let full = serde_json::to_value(default_agent()).expect("a choice serializes");
        let by_choice: SubSessionAgent =
            serde_json::from_value(full).expect("a full choice deserializes");
        assert_eq!(
            by_choice
                .resolve(&default_agent())
                .expect("a full choice always resolves")
                .agent
                .software,
            default_agent().agent.software
        );
    }

    /// The deployment's configured default is the fallback, not a constant.
    ///
    /// `execution.default-agent` / `default-model` were read for task creation
    /// and ignored here, so a sub-session that named no agent ran Claude on an
    /// installation whose whole point was that it does not. The same values
    /// also complete a NAME-only choice, because otherwise
    /// `{"agent": "gemini"}` inherited Claude's `sonnet` and launched Gemini
    /// against a model no Gemini deployment serves.
    #[test]
    #[serial_test::parallel(env)]
    fn the_deployment_default_agent_is_what_an_unnamed_sub_session_falls_back_to() {
        let execution = crate::config::ExecutionConfig {
            default_agent: Some("codex".to_string()),
            default_model: Some("gpt-5".to_string()),
            ..Default::default()
        };

        let fallback = configured_default_agent(&execution);
        assert_eq!(fallback.agent.software, AgentSoftware::Codex);
        assert_eq!(fallback.model, "gpt-5");

        // …and a name-only request keeps the configured model rather than the
        // built-in one.
        let by_name = SubSessionAgent::Name("gemini".to_string());
        let resolved = by_name.resolve(&fallback).expect("`gemini` is a supported agent");
        assert_eq!(resolved.agent.software, AgentSoftware::Gemini);
        assert_eq!(resolved.model, "gpt-5");
    }

    /// A configured name this build does not know does not take the server
    /// down with it: the documented fallback still answers.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_configured_default_agent_falls_back_rather_than_failing() {
        let execution = crate::config::ExecutionConfig {
            default_agent: Some("not-an-agent".to_string()),
            ..Default::default()
        };
        assert_eq!(
            configured_default_agent(&execution).agent.software,
            default_agent().agent.software
        );
    }

    /// A deployment that configured NO default agent has none to give.
    ///
    /// This is M22's mechanism deliverable in its testable form, and it is a
    /// distinction `configured_default_agent` cannot make: that function starts
    /// from the built-in Claude and overlays the configuration, so its answer is
    /// the same object whether an operator wrote `default-agent = "claude"` or
    /// wrote nothing at all. The spawn path used that answer for a sub-session
    /// nothing had named, which is how four of the five `spec_new_deep_*` matrix
    /// cases refined their suites with Claude — and how the fifth did the same
    /// thing invisibly, since for `claude` the invented default and the named
    /// agent coincide.
    ///
    /// Read the assertions as the three answers the spawn path needs:
    /// a configured name is honoured, an empty one is not a name, and an absent
    /// one is `None` so the request can be refused instead of guessed at.
    #[test]
    #[serial_test::parallel(env)]
    fn a_deployment_that_configured_no_default_agent_has_none_to_substitute() {
        let unconfigured = crate::config::ExecutionConfig::default();
        assert!(
            explicitly_configured_default_agent(&unconfigured).is_none(),
            "an unconfigured deployment must not manufacture a default agent; \
             `configured_default_agent` answers {:?} for the same input, and that \
             answer is indistinguishable from an operator who chose Claude",
            configured_default_agent(&unconfigured).agent.software
        );

        let blank = crate::config::ExecutionConfig {
            default_agent: Some("   ".to_string()),
            ..Default::default()
        };
        assert!(
            explicitly_configured_default_agent(&blank).is_none(),
            "whitespace is not a name"
        );

        // A name this build does not know is ALSO nothing: answering an
        // operator's typo with Claude is the same silent substitution one level
        // up, and it is the shape M27 files against budget labels.
        let typo = crate::config::ExecutionConfig {
            default_agent: Some("codx".to_string()),
            ..Default::default()
        };
        assert!(
            explicitly_configured_default_agent(&typo).is_none(),
            "a misspelled default-agent must not resolve to the built-in default"
        );

        // …and a real configured name is still honoured, model and all. The
        // refusal must not cost a deployment the default it actually declared.
        let configured = crate::config::ExecutionConfig {
            default_agent: Some("codex".to_string()),
            default_model: Some("gpt-5".to_string()),
            ..Default::default()
        };
        let chosen = explicitly_configured_default_agent(&configured)
            .expect("a configured, known agent is a default the deployment chose");
        assert_eq!(chosen.agent.software, AgentSoftware::Codex);
        assert_eq!(chosen.model, "gpt-5");
    }

    /// An unknown name does NOT fall back to the default agent.
    ///
    /// A caller that asked for `codex` and silently got Claude has been
    /// answered by something it did not ask for, and nothing in the response
    /// says so. `resolve` returns `None` so the handler can answer 400.
    #[test]
    #[serial_test::parallel(env)]
    fn a_sub_session_naming_an_unknown_agent_does_not_fall_back_to_the_default() {
        let unknown = SubSessionAgent::Name("not-an-agent".to_string());
        assert!(
            unknown.resolve(&default_agent()).is_none(),
            "an unknown agent name must be a request error, not the default agent"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn memory_filename_defense_matches_sdk_spec() {
        assert!(is_valid_memory_filename("decisions.md"));
        assert!(is_valid_memory_filename("m19-notes.md"));
        assert!(!is_valid_memory_filename("../decisions.md"));
        assert!(!is_valid_memory_filename("Decisions.md"));
        assert!(!is_valid_memory_filename("decisions.txt"));
        assert!(!is_valid_memory_filename("-bad.md"));
        assert!(!is_valid_memory_filename(&format!("{}.md", "a".repeat(64))));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn snippet_is_bounded() {
        let snippet = snippet_around("alpha beta gamma delta", 6, 4);
        assert!(snippet.contains("beta"));
        assert!(snippet.len() <= "alpha beta gamma delta".len());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn sdk_sub_session_preserves_task_team_and_rejects_cross_team_parent() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        state.session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&state.db)));

        let tenant = TenantContext::default();
        let team_a = TeamId::new("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa").unwrap();
        let team_b = TeamId::new("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb").unwrap();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'SDK org', 'sdk-org', 'active') \
             ON CONFLICT(id) DO NOTHING",
        )
        .bind(tenant.org_id().as_str())
        .execute(state.db.pool())
        .await
        .unwrap();
        for (team, slug) in [(&team_a, "sdk-team-a"), (&team_b, "sdk-team-b")] {
            sqlx::query(
                "INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, 'active')",
            )
            .bind(team.as_str())
            .bind(tenant.org_id().as_str())
            .bind(slug)
            .bind(slug)
            .execute(state.db.pool())
            .await
            .unwrap();
        }

        let task_id = "sdk-team-a-task";
        TaskStore::for_database(state.db.as_ref(), &tenant)
            .with_team(Some(team_a.clone()))
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.to_string())),
                prompt: "team-scoped SDK task".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .unwrap();
        for (parent_id, team) in [
            ("sdk-parent-team-a", &team_a),
            ("sdk-parent-team-b", &team_b),
        ] {
            ah_local_db::test_insert_minimal_session_row(
                state.db.pool(),
                parent_id,
                tenant.org_id().as_str(),
            )
            .await
            .unwrap();
            sqlx::query("UPDATE sessions SET team_id = ? WHERE id = ?")
                .bind(team.as_str())
                .bind(parent_id)
                .execute(state.db.pool())
                .await
                .unwrap();
        }

        let sdk = SdkAuthContext {
            task_id: task_id.to_string(),
            org_id: Some(tenant.org_id().as_str().to_string()),
            active_team_id: Some(team_a.as_str().to_string()),
            subject: "sdk-team-test".to_string(),
            role: "manager".to_string(),
            origin: None,
            session_id: None,
        };
        let request = |parent: &str| SpawnSubSessionRequest {
            role: "reviewer".to_string(),
            prompt: "review the team-owned task".to_string(),
            // NAMED, though this test is about team isolation rather than about
            // agents. It read `None` and was answered by the built-in default —
            // one of the sites M22's mechanism change makes visible. What it
            // asserts is unaffected; what changes is that the request now says
            // which agent it wanted instead of being handed one.
            agent: Some(SubSessionAgent::Name("claude".to_string())),
            parent_session_ids: vec![parent.to_string()],
            continues_from: None,
            prompt_prefix: None,
            labels: HashMap::new(),
            metadata: Value::Null,
            timeout_minutes: None,
            output_schema: None,
            output_repair_attempts: None,
            requires: Vec::new(),
            tier: None,
            working_copy: None,
            workspace: None,
            launch_slot: None,
            execution: None,
            server_labels: HashMap::new(),
            execution_role: None,
        };

        let error = spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk.clone()),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(request("sdk-parent-team-b")),
        )
        .await
        .expect_err("a Team A task must reject a Team B parent");
        assert!(matches!(error, ServerError::SessionNotFound(_)));

        let (_, Json(created)) = spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(request("sdk-parent-team-a")),
        )
        .await
        .expect("Team A SDK child creation");
        assert_eq!(
            DbSessionStore::team_id_for_session(state.db.pool(), &created.id)
                .await
                .unwrap()
                .as_deref(),
            Some(team_a.as_str()),
            "the SDK child must inherit its task's owning team"
        );
        assert_eq!(
            DbSessionStore::for_database(state.db.as_ref(), &tenant)
                .get(&created.id)
                .await
                .unwrap()
                .and_then(|record| record.task_id)
                .as_deref(),
            Some(task_id),
            "the team-owned SDK child must retain its task link"
        );
    }

    /// Build a task with a database-backed session store, ready to spawn into.
    async fn structured_result_fixture(task_id: &str) -> (AppState, TenantContext) {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        state.session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&state.db)));
        let tenant = TenantContext::default();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'SDK org', 'sdk-org', 'active') \
             ON CONFLICT(id) DO NOTHING",
        )
        .bind(tenant.org_id().as_str())
        .execute(state.db.pool())
        .await
        .unwrap();
        TaskStore::for_database(state.db.as_ref(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.to_string())),
                prompt: "a task whose sub-sessions declare their output".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .unwrap();
        (state, tenant)
    }

    fn verdict_schema() -> Value {
        serde_json::json!({
            "type": "object",
            "required": ["findings"],
            "properties": {
                "findings": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            }
        })
    }

    fn sdk_context(task_id: &str, tenant: &TenantContext, role: &str) -> SdkAuthContext {
        SdkAuthContext {
            task_id: task_id.to_string(),
            org_id: Some(tenant.org_id().as_str().to_string()),
            active_team_id: None,
            subject: format!("session:{role}"),
            role: role.to_string(),
            origin: None,
            session_id: None,
        }
    }

    fn spawn_request(output_schema: Option<Value>, prompt: &str) -> SpawnSubSessionRequest {
        SpawnSubSessionRequest {
            role: "reviewer".to_string(),
            prompt: prompt.to_string(),
            // NAMED. These cases are about declared output shapes and about who
            // may write a result, not about agents — but they built a request
            // that named none, and before M22 the spawn path answered that with
            // the built-in Claude. Naming one keeps each case testing what it
            // was written for and stops it depending on a default that is gone.
            agent: Some(SubSessionAgent::Name("claude".to_string())),
            parent_session_ids: Vec::new(),
            continues_from: None,
            prompt_prefix: None,
            labels: HashMap::new(),
            metadata: Value::Null,
            timeout_minutes: None,
            output_schema,
            output_repair_attempts: None,
            requires: Vec::new(),
            tier: None,
            working_copy: None,
            workspace: None,
            launch_slot: None,
            execution: None,
            server_labels: HashMap::new(),
            execution_role: None,
        }
    }

    /// `submitResult` is NOT role-gated, and this is ASSERTED rather than merely
    /// omitted from the code.
    ///
    /// The spec's reasoning: the call writes only the CALLING session's own
    /// record, so a role gate buys nothing — a prompt-injected implementer can
    /// lie about its own result exactly as it could already lie in prose — while
    /// costing plenty, because a reviewer that could not record its own verdict
    /// would have to launder it through a manager session. What bounds the call
    /// is the task check, exercised by
    /// [`submit_result_refuses_a_session_from_another_task`].
    ///
    /// Every role a token can carry is tried, INCLUDING one no role vocabulary
    /// defines, because a future author adding a gate would most plausibly write
    /// an allowlist and this test must fail for that too.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn submit_result_is_not_role_gated() {
        let task_id = "sdk-structured-result-roles";
        let (state, tenant) = structured_result_fixture(task_id).await;

        for role in [
            "manager",
            "supervisor",
            "reviewer",
            "implementation",
            "research",
            "planning",
            "coordinator",
            "a-role-no-vocabulary-defines",
        ] {
            let sdk = sdk_context(task_id, &tenant, role);
            let (_, Json(child)) = spawn_sub_session(
                Extension(tenant.clone()),
                Extension(sdk.clone()),
                State(state.clone()),
                Path(task_id.to_string()),
                Json(spawn_request(
                    Some(verdict_schema()),
                    &format!("review, as a {role} would spawn it"),
                )),
            )
            .await
            .expect("spawn is not what is under test here");

            let response = submit_result(
                Extension(tenant.clone()),
                Extension(sdk),
                State(state.clone()),
                Path(child.id.clone()),
                Json(serde_json::json!({"findings": []})),
            )
            .await
            .unwrap_or_else(|err| panic!("role {role} was refused: {err}"));
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "role {role} must be able to record its own session's result"
            );
        }
    }

    /// A submitted result is DURABLE: another replica's session store — or
    /// this replica's after a restart — reads it from the session's launch
    /// parameters, not only from the replica that recorded it. Before GW4 the
    /// result lived only in the recording replica's cache, so a `session`
    /// operation read anywhere else settled `output_missing`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_submitted_result_is_read_back_by_a_fresh_session_store() {
        let task_id = "sdk-structured-result-durable";
        let (state, tenant) = structured_result_fixture(task_id).await;
        let sdk = sdk_context(task_id, &tenant, "manager");
        let (_, Json(child)) = spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk.clone()),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(spawn_request(Some(verdict_schema()), "review")),
        )
        .await
        .expect("spawn");
        submit_result(
            Extension(tenant.clone()),
            Extension(sdk),
            State(state.clone()),
            Path(child.id.clone()),
            Json(serde_json::json!({"findings": []})),
        )
        .await
        .expect("submit");
        // A store with an empty cache, as another replica (or a restart) has.
        let fresh = DatabaseSessionStore::new(Arc::clone(&state.db));
        let sessions = task_sessions_in(&fresh, &tenant, task_id).await.expect("list");
        let observed = observe_task_sessions_in(&fresh, &sessions).await;
        assert_eq!(
            observed.get(&child.id).and_then(|session| session.result.clone()),
            Some(serde_json::json!({"findings": []})),
            "the result is read back from durable state"
        );
    }

    /// What DOES bound `submitResult`: the session must belong to the token's
    /// own task. This is the check a role gate would have been a poor proxy for.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn submit_result_refuses_a_session_from_another_task() {
        let task_id = "sdk-structured-result-own-task";
        let (state, tenant) = structured_result_fixture(task_id).await;
        TaskStore::for_database(state.db.as_ref(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId("sdk-structured-result-other-task".to_string())),
                prompt: "a task belonging to someone else".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .unwrap();

        let (_, Json(child)) = spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk_context(task_id, &tenant, "manager")),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(spawn_request(
                Some(verdict_schema()),
                "a child of the FIRST task",
            )),
        )
        .await
        .expect("spawn under the first task");

        // A token for the OTHER task, in the most privileged role there is.
        let error = submit_result(
            Extension(tenant.clone()),
            Extension(sdk_context(
                "sdk-structured-result-other-task",
                &tenant,
                "supervisor",
            )),
            State(state.clone()),
            Path(child.id.clone()),
            Json(serde_json::json!({"findings": []})),
        )
        .await
        .expect_err("a token for another task must not write this session's result");
        assert_eq!(
            error.to_problem().status,
            Some(StatusCode::FORBIDDEN.as_u16())
        );
    }

    /// A spawner must not be able to pre-write its child's result.
    ///
    /// The declared shape exists so a Manager reads a verdict instead of parsing
    /// one. A caller-writable `sdk.result` label would let the spawner
    /// MANUFACTURE the verdict it is about to read — the same failure the
    /// milestone exists to close, arriving by a shorter route.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_spawner_cannot_pre_write_its_child_result() {
        let task_id = "sdk-structured-result-no-preseed";
        let (state, tenant) = structured_result_fixture(task_id).await;

        let mut labels = HashMap::new();
        labels.insert(
            crate::output_schema::RESULT_LABEL.to_string(),
            serde_json::json!({"findings": []}).to_string(),
        );
        labels.insert(
            crate::output_schema::FAILURE_REASON_LABEL.to_string(),
            "definitely-not".to_string(),
        );
        labels.insert("subsystem".to_string(), "kept".to_string());

        let mut request = spawn_request(
            Some(verdict_schema()),
            "a child whose spawner tried to fill in its verdict",
        );
        request.labels = labels;

        let (_, Json(child)) = spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk_context(task_id, &tenant, "manager")),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(request),
        )
        .await
        .expect("spawn");

        assert!(
            !child.labels.contains_key(crate::output_schema::RESULT_LABEL),
            "a spawner wrote its child's result: {:?}",
            child.labels
        );
        assert!(
            !child.labels.contains_key(crate::output_schema::FAILURE_REASON_LABEL),
            "a spawner wrote its child's failure reason: {:?}",
            child.labels
        );
        assert_eq!(
            child.labels.get("subsystem").map(String::as_str),
            Some("kept"),
            "stripping the server's own labels must not strip the caller's"
        );
        assert_eq!(
            child.result, None,
            "a session that has not run has produced nothing"
        );
    }

    /// A task whose workspace is a real git repository, for the sub-session
    /// workspace cases: `{ path }` is accepted only for a worktree of it.
    async fn workspace_fixture(
        task_id: &str,
    ) -> (AppState, TenantContext, tempfile::TempDir, PathBuf) {
        let (state, tenant) = structured_result_fixture(&format!("{task_id}-unused")).await;
        let root = tempfile::tempdir().expect("tempdir");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");
        let git = |dir: &FsPath, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .reliable_output()
                .expect("run git");
            assert!(output.status.success(), "git {args:?}: {output:?}");
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "seed",
            ],
        );
        TaskStore::for_database(state.db.as_ref(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.to_string())),
                prompt: "a task whose reviewers each want a tree of their own".to_string(),
                workspace_path: Some(repo.to_string_lossy().into_owned()),
                created_by_user_id: None,
            })
            .await
            .unwrap();
        (state, tenant, root, repo)
    }

    async fn spawn(
        state: &AppState,
        tenant: &TenantContext,
        task_id: &str,
        request: SpawnSubSessionRequest,
    ) -> ServerResult<TaskSessionInfo> {
        spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk_context(task_id, tenant, "manager")),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(request),
        )
        .await
        .map(|(_, Json(info))| info)
    }

    /// A sub-session may ask the daemon for a workspace of its own: the session
    /// record names the mode the executor provisions with and the branch its
    /// checkout starts on, and says the workspace is still being provisioned —
    /// the executor writes where it is once it exists.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_sub_session_can_ask_for_a_workspace_of_its_own() {
        let task_id = "sdk-sub-session-own-workspace";
        let (state, tenant, _root, repo) = workspace_fixture(task_id).await;
        let mut request = spawn_request(None, "review in a worktree");
        request.workspace = Some(
            serde_json::from_value(serde_json::json!({
                "workingCopy": "worktree",
                "branch": "ah-review-security-run1",
            }))
            .expect("a workspace request"),
        );
        let child = spawn(&state, &tenant, task_id, request).await.expect("spawn");
        assert_eq!(
            child
                .labels
                .get(crate::sub_session_workspace::WORKSPACE_STATE_LABEL)
                .map(String::as_str),
            Some("provisioning")
        );
        assert_eq!(
            child
                .labels
                .get(crate::sub_session_workspace::WORKSPACE_REQUESTED_BRANCH_LABEL)
                .map(String::as_str),
            Some("ah-review-security-run1")
        );
        let record = state
            .session_store
            .get_session(&child.id)
            .await
            .expect("read the session")
            .expect("the session exists");
        assert_eq!(record.session.workspace.snapshot_provider, "git_worktree");
        assert_eq!(
            record.session.workspace.mount_path,
            repo.to_string_lossy(),
            "the executor provisions FROM the task's workspace"
        );
    }

    /// A sub-session that names no agent runs the agent of the task's FIRST
    /// session, however many sessions running other agents the task has
    /// since: the inheritance reads the task's sessions oldest first, not in
    /// the session store's (map) order. Found by the OpenTelemetry M5 campaign
    /// test, whose unnamed Reviewer sometimes ran as the Codex Implementer
    /// spawned just before it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_unnamed_sub_session_inherits_the_first_sessions_agent() {
        let task_id = "sdk-sub-session-inherits-first-agent";
        let (state, tenant, _root, _repo) = workspace_fixture(task_id).await;
        let first = spawn(&state, &tenant, task_id, spawn_request(None, "manage"))
            .await
            .expect("the first session");
        // Creation times are stored to the millisecond: keep the first
        // strictly the oldest.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        for index in 0..16 {
            let mut sibling = spawn_request(None, &format!("implement part {index}"));
            sibling.agent = Some(SubSessionAgent::Name("codex".to_string()));
            spawn(&state, &tenant, task_id, sibling).await.expect("a Codex sibling");
        }
        for attempt in 0..3 {
            let mut unnamed = spawn_request(None, "review");
            unnamed.agent = None;
            let child = spawn(&state, &tenant, task_id, unnamed).await.expect("spawn");
            let record = state.session_store.get_session(&child.id).await.unwrap().unwrap();
            assert_eq!(
                record.session.agent.agent.software,
                AgentSoftware::Claude,
                "attempt {attempt}: the unnamed sub-session inherits {}'s agent",
                first.id
            );
        }
    }

    /// `workingCopy` and `workspace` are refused together.
    ///
    /// They give the tree different owners — the daemon releases a
    /// `workingCopy` workspace with its session, the loop releases a
    /// `workspace` one with its cleanup token — so a request naming both is
    /// ambiguous about which lifecycle applies, and no session row is written.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn working_copy_and_workspace_are_mutually_exclusive() {
        let task_id = "sdk-sub-session-working-copy-and-workspace";
        let (state, tenant, _root, _repo) = workspace_fixture(task_id).await;
        let mut request = spawn_request(None, "review in two kinds of tree at once");
        request.working_copy = Some(SubSessionWorkingCopy::Worktree);
        request.workspace = Some(
            serde_json::from_value(serde_json::json!({ "workingCopy": "worktree" }))
                .expect("a workspace request"),
        );
        match spawn(&state, &tenant, task_id, request).await {
            Err(ServerError::BadRequest(message)) => assert!(
                message.contains("mutually exclusive"),
                "the refusal names the conflict: {message}"
            ),
            other => panic!("workingCopy with workspace must be a 400, got {other:?}"),
        }
        let sessions = task_sessions(&state, &tenant, task_id).await.expect("read sessions");
        assert!(sessions.is_empty(), "a refused spawn writes no session row");
    }

    /// The workspace a sub-session may name directly is a worktree of the
    /// task's own repository — and nothing else. A task-scoped token must not
    /// be able to start an agent anywhere on the host.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_named_workspace_must_be_a_worktree_of_the_tasks_repository() {
        let task_id = "sdk-sub-session-named-workspace";
        let (state, tenant, root, repo) = workspace_fixture(task_id).await;
        let worktree = root.path().join("coordinator");
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["worktree", "add", "-q", "-b", "ah-review/run1"])
            .arg(&worktree)
            .reliable_output()
            .expect("add a worktree");
        assert!(output.status.success(), "{output:?}");

        let mut request = spawn_request(None, "resolve the conflict");
        request.workspace = Some(
            serde_json::from_value(serde_json::json!({ "path": worktree }))
                .expect("a path request"),
        );
        let child = spawn(&state, &tenant, task_id, request).await.expect("a worktree is accepted");
        let record = state.session_store.get_session(&child.id).await.unwrap().unwrap();
        assert_eq!(
            PathBuf::from(&record.session.workspace.mount_path),
            std::fs::canonicalize(&worktree).unwrap()
        );
        assert_eq!(record.session.workspace.snapshot_provider, "in_place");

        let inside = worktree.join("src");
        std::fs::create_dir_all(&inside).expect("a directory inside the worktree");
        // Elsewhere on the host, the main checkout, and a subdirectory of the
        // very worktree that is accepted.
        for elsewhere in [
            root.path().to_path_buf(),
            std::env::temp_dir(),
            repo.clone(),
            inside,
        ] {
            let mut request = spawn_request(None, "resolve the conflict");
            request.workspace = Some(
                serde_json::from_value(serde_json::json!({ "path": elsewhere }))
                    .expect("a path request"),
            );
            assert!(
                matches!(
                    spawn(&state, &tenant, task_id, request).await,
                    Err(ServerError::BadRequest(_))
                ),
                "{} must be refused",
                elsewhere.display()
            );
        }
    }

    /// A continuation may work in a sibling's tree only once the sibling has
    /// one, and only a sibling of the same task.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_continuation_works_only_in_a_ready_sibling_tree() {
        let task_id = "sdk-sub-session-same-as";
        let (state, tenant, _root, _repo) = workspace_fixture(task_id).await;
        let mut first = spawn_request(None, "review");
        first.workspace = Some(
            serde_json::from_value(serde_json::json!({ "workingCopy": "worktree" }))
                .expect("a workspace request"),
        );
        let first = spawn(&state, &tenant, task_id, first).await.expect("spawn");
        let mut nudge = spawn_request(None, "fix your report");
        nudge.workspace = Some(
            serde_json::from_value(serde_json::json!({ "sameAs": first.id }))
                .expect("a sameAs request"),
        );
        assert!(
            matches!(
                spawn(&state, &tenant, task_id, nudge).await,
                Err(ServerError::BadRequest(_))
            ),
            "a sibling still being provisioned has no tree to share"
        );
    }

    /// `sameAs` answers a session of ANOTHER task exactly as it answers an id
    /// that does not exist: membership is checked before anything about the
    /// named session is looked up, so the field cannot be used to probe which
    /// session ids exist.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn same_as_does_not_reveal_whether_a_foreign_session_exists() {
        let task_id = "sdk-sub-session-same-as-oracle";
        let other_task = "sdk-sub-session-same-as-oracle-other";
        let (state, tenant, _root, repo) = workspace_fixture(task_id).await;
        TaskStore::for_database(state.db.as_ref(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(other_task.to_string())),
                prompt: "another task".to_string(),
                workspace_path: Some(repo.to_string_lossy().into_owned()),
                created_by_user_id: None,
            })
            .await
            .unwrap();
        let foreign = spawn(
            &state,
            &tenant,
            other_task,
            spawn_request(None, "elsewhere"),
        )
        .await
        .expect("a session of another task");
        let refusal = |name: &str| {
            let mut nudge = spawn_request(None, "fix your report");
            nudge.workspace = Some(
                serde_json::from_value(serde_json::json!({ "sameAs": name }))
                    .expect("a sameAs request"),
            );
            nudge
        };
        let message = |outcome: ServerResult<TaskSessionInfo>, name: &str| match outcome {
            Err(ServerError::BadRequest(message)) => message.replace(name, "<id>"),
            other => panic!("sameAs {name} must be a 400, got {other:?}"),
        };
        let foreign_answer = message(
            spawn(&state, &tenant, task_id, refusal(&foreign.id)).await,
            &foreign.id,
        );
        let missing = "00000000-0000-0000-0000-000000000000";
        let missing_answer = message(
            spawn(&state, &tenant, task_id, refusal(missing)).await,
            missing,
        );
        assert_eq!(foreign_answer, missing_answer);
    }

    /// The launcher flags a sub-session runs with come from the envelope stored
    /// on its TASK row, rendered by the executor at launch — a spawn records
    /// only the slot it named, cannot name a slot the envelope does not
    /// declare, and is refused outright if it tries to write a launch or
    /// workspace label itself. A spawn that names no slot still gets every
    /// task-wide flag: the envelope applies to every sub-session of the task.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn launch_flags_come_from_the_tasks_envelope_never_the_spawn() {
        let task_id = "sdk-sub-session-launch-envelope";
        let (state, tenant, _root, _repo) = workspace_fixture(task_id).await;

        // No envelope: naming a slot is refused.
        let mut request = spawn_request(None, "review");
        request.launch_slot = Some("security".to_string());
        assert!(matches!(
            spawn(&state, &tenant, task_id, request).await,
            Err(ServerError::BadRequest(_))
        ));

        let envelope: ah_rest_api_contract::SubSessionLaunchEnvelope =
            serde_json::from_value(serde_json::json!({
                "sandbox": true,
                "allowNetwork": true,
                "homeIsolation": "isolated",
                "account": "default-account",
                "slots": { "security": { "account": "work" } },
            }))
            .expect("an envelope");
        TaskStore::for_database(state.db.as_ref(), &tenant)
            .set_sub_session_launch(
                &TaskId(task_id.to_string()),
                &serde_json::to_value(&envelope).expect("encode"),
            )
            .await
            .expect("store the envelope on the task row");
        let stored = crate::sub_session_workspace::stored_launch_envelope(
            state.db.as_ref(),
            &tenant,
            task_id,
        )
        .await
        .expect("read back")
        .expect("the task declared one");
        assert_eq!(stored, envelope);

        // A spawner trying to choose its own flags or its own workspace.
        for (key, value) in [
            ("ah.launch.args", r#"["--no-sandbox"]"#),
            ("ah.launch.env", r#"[["PATH","/evil"]]"#),
            (crate::sub_session_workspace::LAUNCH_SLOT_LABEL, "security"),
            (crate::sub_session_workspace::WORKSPACE_PATH_LABEL, "/"),
            (
                crate::sub_session_workspace::WORKSPACE_REQUESTED_BRANCH_LABEL,
                "--upload-pack=x",
            ),
        ] {
            let mut request = spawn_request(None, "review");
            request.labels.insert(key.to_string(), value.to_string());
            assert!(
                matches!(
                    spawn(&state, &tenant, task_id, request).await,
                    Err(ServerError::BadRequest(_))
                ),
                "a spawn writing {key} must be refused"
            );
        }

        let mut request = spawn_request(None, "review");
        request.launch_slot = Some("security".to_string());
        let child = spawn(&state, &tenant, task_id, request).await.expect("spawn");
        assert_eq!(
            child
                .labels
                .get(crate::sub_session_workspace::LAUNCH_SLOT_LABEL)
                .map(String::as_str),
            Some("security")
        );
        assert!(
            !child
                .labels
                .keys()
                .any(|key| key.starts_with("ah.launch.") && key != "ah.launch.slot"),
            "no launcher flag is stored on the session: {:?}",
            child.labels
        );
        let plan = crate::sub_session_workspace::launch_plan(Some(&stored), &child.labels)
            .expect("a declared slot")
            .expect("a plan");
        assert_eq!(
            plan.args,
            vec![
                "--home-isolation",
                "isolated",
                "--account",
                "work",
                "__enable_sandbox",
                "--allow-network",
                "true",
            ]
        );

        let mut request = spawn_request(None, "review");
        request.launch_slot = Some("not-a-slot".to_string());
        assert!(matches!(
            spawn(&state, &tenant, task_id, request).await,
            Err(ServerError::BadRequest(_))
        ));

        // No slot: the envelope's own account AND its sandbox — never the
        // launcher defaults.
        let child = spawn(&state, &tenant, task_id, spawn_request(None, "review"))
            .await
            .expect("spawn");
        let plan = crate::sub_session_workspace::launch_plan(Some(&stored), &child.labels)
            .expect("no slot")
            .expect("a plan");
        assert!(plan.args.windows(2).any(|pair| pair == ["--account", "default-account"]));
        assert!(plan.args.iter().any(|arg| arg == "__enable_sandbox"));
    }

    /// A schema nobody can evaluate is refused where the CALLER declared it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_sub_session_cannot_declare_an_uncompilable_schema() {
        let task_id = "sdk-structured-result-bad-schema";
        let (state, tenant) = structured_result_fixture(task_id).await;

        let error = spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk_context(task_id, &tenant, "manager")),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(spawn_request(
                Some(serde_json::json!({"type": "not-a-type"})),
                "review",
            )),
        )
        .await
        .expect_err("an uncompilable schema is a request error");
        assert_eq!(
            error.to_problem().status,
            Some(StatusCode::BAD_REQUEST.as_u16())
        );

        // A repair budget without a shape to repair towards is a caller mistake
        // worth naming rather than silently ignoring.
        let mut orphan_budget = spawn_request(None, "review");
        orphan_budget.output_repair_attempts = Some(5);
        let error = spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk_context(task_id, &tenant, "manager")),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(orphan_budget),
        )
        .await
        .expect_err("a repair budget without a schema is meaningless");
        assert_eq!(
            error.to_problem().status,
            Some(StatusCode::BAD_REQUEST.as_u16())
        );
    }
    /// The SDK sub-session handler stores `parent_session_ids` exactly as the
    /// spawn helper sent them, including when the spawner is itself a child.
    ///
    /// The shared spawn path in `ah-lib/loops/spawn-parentage.ts` can be
    /// perfectly correct and the ledger still wrong, because what the ledger
    /// holds is whatever THIS handler writes. Two ways it could be wrong are
    /// pinned here, and they fail differently: flattening a grandchild to the
    /// root (the chain's second level replaced by its first) and dropping the
    /// chain (no edge at all). Both would have left a live grandchild
    /// invisible while it shared a workspace clone with its parent, which is
    /// what this campaign observed.
    ///
    /// Read back through `SessionStore::get` — the durable row the local daemon
    /// serves `ah session` from — rather than off the handler's own response,
    /// because the response is the handler repeating itself.
    ///
    /// @tag fanout
    /// @tag ah-rest-server
    /// @spec specs/Task-Orchestration-SDK.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_the_sub_session_handler_persists_parentage_and_depth() {
        let task_id = "sdk-parentage-depth";
        let (state, tenant) = structured_result_fixture(task_id).await;

        // The root: a session that exists before the fan-out, which is what a
        // spawner names. `require_tenant_parent_sessions` refuses a parent that
        // is not a session at all, so this row is the premise of the test
        // rather than scaffolding around it.
        let root = "sdk-parentage-root";
        ah_local_db::test_insert_minimal_session_row(
            state.db.pool(),
            root,
            tenant.org_id().as_str(),
        )
        .await
        .unwrap();

        let spawn = |parent: &str, prompt: &str| {
            let mut request = spawn_request(None, prompt);
            request.parent_session_ids = vec![parent.to_string()];
            request
        };

        let stored_parents = |state: AppState, tenant: TenantContext, id: String| async move {
            let record = DbSessionStore::for_database(state.db.as_ref(), &tenant)
                .get(&id)
                .await
                .unwrap()
                .expect("the spawned session has a durable row");
            ah_local_db::SpawnParentage::decode(record.parent_session_ids.as_deref())
        };

        let (_, Json(child)) = spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk_context(task_id, &tenant, "manager")),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(spawn(root, "the child of the root")),
        )
        .await
        .expect("spawn a child of the root");

        assert_eq!(
            stored_parents(state.clone(), tenant.clone(), child.id.clone()).await,
            ah_local_db::SpawnParentage::of_spawner(root),
            "a child must be stored as a child of the session that spawned it"
        );

        // The spawner is now itself a child. Nothing about this request says so
        // — which is the point: the handler must not consult the spawner's own
        // parentage and re-derive an answer from it.
        let (_, Json(grandchild)) = spawn_sub_session(
            Extension(tenant.clone()),
            Extension(sdk_context(task_id, &tenant, "manager")),
            State(state.clone()),
            Path(task_id.to_string()),
            Json(spawn(&child.id, "the child of the child")),
        )
        .await
        .expect("spawn a grandchild");

        let recorded = stored_parents(state.clone(), tenant.clone(), grandchild.id.clone()).await;
        assert_eq!(
            recorded,
            ah_local_db::SpawnParentage::of_spawner(child.id.clone()),
            "a grandchild must be stored as a child of ITS spawner, verbatim"
        );
        // Stated separately so the failure says which defect occurred: a
        // flattening handler writes the root here, and a dropping one writes
        // nothing.
        assert!(
            !recorded.ids().contains(&root.to_string()),
            "the grandchild's chain was flattened to the root: {recorded:?}"
        );
        assert_ne!(
            recorded,
            ah_local_db::SpawnParentage::Detached,
            "the grandchild's chain was dropped"
        );

        // And the response the spawner reads agrees with the row, so a loop
        // that trusts the response is not told a different story from the one
        // a supervising agent reads out of the ledger.
        assert_eq!(grandchild.parent_session_ids, vec![child.id.clone()]);
    }

    /// A hosted deployment that places sessions on the organization's own
    /// executors builds an execution session's `ExecuteOperation` from its
    /// operation's durable record, read through the server-owned labels the
    /// operation dispatcher sets. An execution session that names no
    /// operation, no attempt, or an operation its task does not have is
    /// refused in `create_sub_session` itself — which every admission path
    /// goes through — before any session row or launch parameters exist, so
    /// nothing can ever be placed on an executor as an execution without the
    /// pinned program it must run. (The real hosted boot with an executor
    /// running both kinds is `hosted_operations_run_scripts_and_workflows_on_the_orgs_executor`
    /// in `tests/hosted_boot_pg.rs`.)
    ///
    /// @tag ah-rest-server
    /// @spec specs/Graph-Workflows.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_hosted_execution_session_must_name_an_operation_of_its_task() {
        let task_id = "sdk-hosted-execution-refused";
        let (mut state, tenant) = structured_result_fixture(task_id).await;
        state.config.deployment_mode = DeploymentMode::MultiTenant;
        state.config.platform.enabled = true;
        state.config.platform.byo_executor_enabled = true;
        assert_eq!(
            crate::hosted_placement::session_execution(&state.config),
            crate::hosted_placement::SessionExecution::OrgExecutor,
            "the premise: sessions are placed on the organization's executors"
        );
        // Every session row and every launch-parameter row: a refusal that
        // recorded either half of a session would show up here.
        let count = |table: &'static str| {
            let pool = state.db.pool();
            async move {
                sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
                    .fetch_one(pool)
                    .await
                    .unwrap_or_else(|error| panic!("count {table}: {error}"))
            }
        };
        let recorded = || async { (count("sessions").await, count("task_launch_params").await) };
        let before = recorded().await;

        let unknown_operation = "op_0123456789abcdef0123456789abcdef".to_string();
        for role in EXECUTION_ROLES {
            for (labels, refusal) in [
                (HashMap::new(), "must name its operation"),
                (
                    HashMap::from([(
                        crate::task_operations::OPERATION_LABEL.to_string(),
                        unknown_operation.clone(),
                    )]),
                    "must name its attempt",
                ),
                (
                    HashMap::from([
                        (
                            crate::task_operations::OPERATION_LABEL.to_string(),
                            unknown_operation.clone(),
                        ),
                        (
                            crate::task_operations::OPERATION_ATTEMPT_LABEL.to_string(),
                            "1".to_string(),
                        ),
                    ]),
                    "does not have",
                ),
            ] {
                let mut request = spawn_request(None, &format!("run the pinned {role}"));
                request.role = (*role).to_string();
                request.execution_role = Some(*role);
                request.server_labels = labels;
                let error = create_sub_session(&state, &tenant, task_id, request)
                    .await
                    .expect_err("a hosted execution session without its operation is refused");
                assert!(
                    matches!(&error, ServerError::Internal(detail) if detail.contains(refusal)),
                    "a '{role}' execution session: expected a refusal containing '{refusal}', \
                     got {error:?}"
                );
            }
        }

        assert_eq!(
            recorded().await,
            before,
            "a refused execution session must record no session row and no launch parameters"
        );
    }

    /// A hosted deployment places a sub-session on the organization's own
    /// executor, given a copy of its task's sandbox; that launch carries none
    /// of it, so a task whose sandbox asks for a restriction it drops spawns
    /// no sub-session there, and the refusal names the key. A task whose
    /// sandbox holds only the server's own defaults is accepted. (Hidden and
    /// read-only paths are refused on every server: `crate::task_limits`.)
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_hosted_sub_session_is_refused_a_restriction_its_launch_drops() {
        for (index, (sandbox, key)) in [
            (
                serde_json::json!({"mode": "static"}),
                Some("sandbox.mode \"static\""),
            ),
            (
                serde_json::json!({"overlay-paths": ["/srv/overlay"]}),
                Some("sandbox.overlay-paths"),
            ),
            (
                serde_json::json!({"mode": "dynamic", "allow-network": false}),
                None,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let task_id = format!("sdk-hosted-placed-sandbox-{index}");
            let (mut state, tenant) = structured_result_fixture(&task_id).await;
            let first = create_sub_session(
                &state,
                &tenant,
                &task_id,
                spawn_request(None, "the task's first session"),
            )
            .await
            .expect("the task's first session, on this server");
            let mut recorded = state
                .session_store
                .get_session(&first.id)
                .await
                .expect("read")
                .expect("the first session");
            recorded.session.sandbox = Some(serde_json::from_value(sandbox).expect("a sandbox"));
            state
                .session_store
                .update_session(&first.id, &recorded)
                .await
                .expect("record the task's sandbox");
            // On this server, which carries the sandbox, a sub-session given
            // a copy of it is not refused for it.
            if let Err(error) = create_sub_session(
                &state,
                &tenant,
                &task_id,
                spawn_request(None, "a sub-session on this server"),
            )
            .await
            {
                assert!(
                    !error.to_string().contains("enrolled executor: the executor's launch"),
                    "on this server: {error:?}"
                );
            }
            state.config.deployment_mode = DeploymentMode::MultiTenant;
            state.config.platform.enabled = true;
            state.config.platform.byo_executor_enabled = true;
            let outcome = create_sub_session(
                &state,
                &tenant,
                &task_id,
                spawn_request(None, "a placed sub-session"),
            )
            .await;
            match key {
                Some(key) => assert!(
                    matches!(&outcome, Err(ServerError::BadRequest(text))
                        if text.starts_with(key) && text.contains("enrolled executor")),
                    "{key} is refused by its name: {outcome:?}"
                ),
                None => {
                    if let Err(error) = outcome {
                        assert!(
                            !error.to_string().contains("enrolled executor: the executor's launch"),
                            "{error:?}"
                        );
                    }
                }
            }
        }
    }

    /// A sub-session runs under a copy of its task's sandbox: it is refused,
    /// naming the setting, when that hides or overlays a place its launch would
    /// not apply. Control: without the list it is not refused for one.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_sub_session_whose_launch_would_not_apply_a_path_list_is_refused() {
        let task_id = "sdk-sub-session-path-lists";
        let (state, tenant) = structured_result_fixture(task_id).await;
        let first = create_sub_session(&state, &tenant, task_id, spawn_request(None, "the first"))
            .await
            .expect("the task's first session");
        for key in ["blacklist-paths", "overlay-paths", ""] {
            let mut sandbox = serde_json::json!({ "mode": "dynamic" });
            if !key.is_empty() {
                sandbox[key] = serde_json::json!(["/srv/place"]);
            }
            let mut stored = state
                .session_store
                .get_session(&first.id)
                .await
                .expect("read")
                .expect("the first session");
            stored.session.sandbox = Some(serde_json::from_value(sandbox).expect("a sandbox"));
            state
                .session_store
                .update_session(&first.id, &stored)
                .await
                .expect("record the task's sandbox");
            let spawned =
                create_sub_session(&state, &tenant, task_id, spawn_request(None, "another")).await;
            let why = spawned.err().map(|error| error.to_string()).unwrap_or_default();
            // A hidden path is a limit of its task, which is asked first and names
            // the setting alone (`crate::task_limits`).
            let named = match key {
                "blacklist-paths" => "sandbox.blacklist-paths".to_string(),
                _ => format!("sandbox.{key} names \"/srv/place\""),
            };
            assert_eq!(
                why.contains(&named),
                !key.is_empty(),
                "{key:?} spawned: {why:?}"
            );
        }
    }

    /// A sub-session of a task stored with a sandbox profile the server does not
    /// support is refused by the profile's name. Control: under `local` it is
    /// not refused for the profile.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_sub_session_under_an_unsupported_sandbox_profile_is_refused() {
        let task_id = "sdk-sub-session-profile";
        let (state, tenant) = structured_result_fixture(task_id).await;
        let first = create_sub_session(&state, &tenant, task_id, spawn_request(None, "the first"))
            .await
            .expect("the task's first session");
        for (name, supported) in [("default-tight", false), ("local", true)] {
            let mut stored = state
                .session_store
                .get_session(&first.id)
                .await
                .expect("read")
                .expect("the first session");
            stored.session.sandbox = Some(
                serde_json::from_value(serde_json::json!({ "profile": name })).expect("a sandbox"),
            );
            state
                .session_store
                .update_session(&first.id, &stored)
                .await
                .expect("record the task's sandbox");
            let spawned =
                create_sub_session(&state, &tenant, task_id, spawn_request(None, "another")).await;
            let why = spawned.err().map(|error| error.to_string()).unwrap_or_default();
            assert_eq!(
                why.contains(&format!("sandbox.profile {name:?} is not supported")),
                !supported,
                "a sub-session under the profile {name}: {why:?}"
            );
        }
    }

    /// A sub-session may ask for a workspace of its own, and a continuation may
    /// inherit the workspace its predecessor holds — but only once that
    /// predecessor's turn has ended, and only from the same task.
    ///
    /// The accepted path: a speculative explorer spawned `worktree` is recorded
    /// with that provider; once its turn has ended (and the executor has given
    /// it a mount), a continuation spawned `inherit` from it runs at that mount
    /// with nothing new to provision. Refusals, each the accepted request plus
    /// one change: no `continuesFrom` (400), a predecessor still running (409),
    /// a predecessor whose workspace a continuation already inherited (409),
    /// and a predecessor of another task (400). A spawner cannot forge the
    /// server-owned label that records the inheritance. Read back from the
    /// durable row, not from the handler's response.
    ///
    /// @tag fanout
    /// @tag ah-rest-server
    /// @spec specs/Task-Orchestration-SDK.md
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_continuation_inherits_its_predecessors_workspace_only_after_its_turn() {
        let task_id = "sdk-inherit-workspace";
        let (state, tenant) = structured_result_fixture(task_id).await;
        let spawn = |prompt: &str, mode: SubSessionWorkingCopy, from: Option<&str>| {
            let mut request = spawn_request(None, prompt);
            request.working_copy = Some(mode);
            request.continues_from = from.map(str::to_string);
            request
        };
        // Boxed: in an unoptimized build the handler's future is large, and
        // the test body's poll frame keeps a stack slot for every future it
        // awaits; awaited inline at its four call sites, it overflowed the
        // 2 MiB test thread.
        let call = |state: AppState, tenant: TenantContext, task: &str, request| {
            let task = task.to_string();
            Box::pin(async move {
                spawn_sub_session(
                    Extension(tenant.clone()),
                    Extension(sdk_context(&task, &tenant, "manager")),
                    State(state),
                    Path(task),
                    Json(request),
                )
                .await
                .map(|(_, Json(info))| info)
            })
        };
        let row = |state: AppState, id: String| async move {
            state.session_store.get_session(&id).await.unwrap().expect("a durable row")
        };

        let explorer = call(
            state.clone(),
            tenant.clone(),
            task_id,
            spawn("explore a direction", SubSessionWorkingCopy::Worktree, None),
        )
        .await
        .expect("spawn the explorer");
        assert_eq!(
            row(state.clone(), explorer.id.clone())
                .await
                .session
                .workspace
                .snapshot_provider,
            "git_worktree"
        );

        // Still running: two live agents in one tree is refused.
        let running = call(
            state.clone(),
            tenant.clone(),
            task_id,
            spawn(
                "narrowed",
                SubSessionWorkingCopy::Inherit,
                Some(&explorer.id),
            ),
        )
        .await
        .expect_err("a running predecessor's workspace cannot be inherited");
        assert!(matches!(running, ServerError::Conflict(_)), "{running:?}");

        // The turn ends, holding the worktree the executor gave it.
        let mut ended = row(state.clone(), explorer.id.clone()).await;
        ended.session.status = SessionStatus::Completed;
        ended.session.workspace.mount_path = "/tmp/ah-test-worktree-explorer".to_string();
        state.session_store.update_session(&explorer.id, &ended).await.unwrap();

        let unnamed = call(
            state.clone(),
            tenant.clone(),
            task_id,
            spawn("narrowed", SubSessionWorkingCopy::Inherit, None),
        )
        .await
        .expect_err("inherit names no predecessor");
        assert!(matches!(unnamed, ServerError::BadRequest(_)), "{unnamed:?}");

        let continuation = call(
            state.clone(),
            tenant.clone(),
            task_id,
            spawn(
                "narrowed",
                SubSessionWorkingCopy::Inherit,
                Some(&explorer.id),
            ),
        )
        .await
        .expect("continue the ended explorer in its workspace");
        let continued = row(state.clone(), continuation.id.clone()).await.session;
        assert_eq!(
            continued.workspace.mount_path,
            "/tmp/ah-test-worktree-explorer"
        );
        assert_eq!(continued.workspace.snapshot_provider, "in_place");
        assert_eq!(
            continued.continues_from.as_deref(),
            Some(explorer.id.as_str())
        );
        assert_eq!(
            continued.task.labels.get(INHERITED_WORKSPACE_LABEL).map(String::as_str),
            Some(explorer.id.as_str()),
            "the continuation records whose workspace it holds"
        );

        // The workspace is handed over once: a second continuation of the same
        // explorer would be a second agent in the tree the first one works in.
        let twice = call(
            state.clone(),
            tenant.clone(),
            task_id,
            spawn(
                "narrowed again",
                SubSessionWorkingCopy::Inherit,
                Some(&explorer.id),
            ),
        )
        .await
        .expect_err("a workspace already inherited cannot be inherited again");
        assert!(matches!(twice, ServerError::Conflict(_)), "{twice:?}");

        // A spawner cannot write the label itself, which would let a session
        // pose as the holder of another's workspace.
        let mut forged = spawn("forged", SubSessionWorkingCopy::Worktree, None);
        forged.labels.insert(
            INHERITED_WORKSPACE_LABEL.to_string(),
            "someone-else".to_string(),
        );
        let forged = call(state.clone(), tenant.clone(), task_id, forged)
            .await
            .expect("spawn with a forged label");
        assert_eq!(
            row(state.clone(), forged.id.clone())
                .await
                .session
                .task
                .labels
                .get(INHERITED_WORKSPACE_LABEL),
            None,
            "a spawner-supplied inheritance label is stripped"
        );

        // A session of another task never hands its tree over.
        let other_task = "sdk-inherit-other-task";
        TaskStore::for_database(state.db.as_ref(), &tenant)
            .create(&CreateTaskParams {
                id: Some(TaskId(other_task.to_string())),
                prompt: "another task".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .unwrap();
        let foreign = call(
            state.clone(),
            tenant.clone(),
            other_task,
            spawn(
                "narrowed",
                SubSessionWorkingCopy::Inherit,
                Some(&explorer.id),
            ),
        )
        .await
        .expect_err("a session of another task is not inherited");
        assert!(matches!(foreign, ServerError::BadRequest(_)), "{foreign:?}");
    }

    /// The field the handler concatenates onto the prompt is named and
    /// documented as a prompt prefix, and no compaction behaviour answers to it.
    ///
    /// Three claims, because the misreading had three parts. The NAME: the field
    /// is `prompt_prefix`, asserted by being read by that name, so renaming it
    /// back to `compaction_prompt` does not compile. The BEHAVIOUR: the whole of
    /// its effect is a prefix and a blank line, with the caller's prompt
    /// surviving byte for byte — a compaction surface would shorten or rewrite
    /// it. And the INDEPENDENCE from continuation: the same request with and
    /// without `continuesFrom` produces an identical prompt, so nothing about
    /// "this is a continuation" is what the field is for.
    ///
    /// The old spelling is still accepted, and that is asserted too: a rename
    /// that broke every older client would be a worse defect than the
    /// misleading name.
    ///
    /// @tag fanout
    /// @tag ah-rest-server
    /// @spec specs/Task-Orchestration-SDK.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_compaction_prompt_is_named_for_what_the_handler_does_with_it() {
        /// Long enough that a summarising or truncating implementation could
        /// not return it unchanged by accident.
        fn long_prompt() -> String {
            (0..200).map(|i| format!("line {i} of the work to be done\n")).collect()
        }

        let parse = |body: Value| {
            serde_json::from_value::<SpawnSubSessionRequest>(body)
                .expect("a spawn request deserialises")
        };

        let prompt = long_prompt();
        let prefix = "Context carried forward from the previous session.";

        // THE NAME. Read by field name, so the rename is pinned at compile time.
        let canonical = parse(serde_json::json!({
            "role": "reviewer",
            "prompt": prompt,
            "promptPrefix": prefix,
        }));
        assert_eq!(canonical.prompt_prefix.as_deref(), Some(prefix));

        // THE BEHAVIOUR. A prefix, a blank line, and the caller's prompt
        // untouched — asserted on the bytes rather than on a `contains`, which
        // a truncating implementation would also satisfy.
        let effective = canonical.effective_prompt();
        assert_eq!(effective, format!("{prefix}\n\n{prompt}"));
        assert_eq!(effective.len(), prefix.len() + 2 + prompt.len());
        assert!(effective.ends_with(&prompt));

        // No prefix: the prompt is the prompt.
        let bare = parse(serde_json::json!({ "role": "reviewer", "prompt": prompt }));
        assert_eq!(bare.prompt_prefix, None);
        assert_eq!(bare.effective_prompt(), prompt);

        // INDEPENDENCE FROM CONTINUATION. If this field were a compaction
        // control, whether the session continues another would have to matter
        // to it. It does not, and that is the whole reason the old name was
        // wrong.
        let continuation = parse(serde_json::json!({
            "role": "reviewer",
            "prompt": prompt,
            "promptPrefix": prefix,
            "continuesFrom": "ses-previous",
        }));
        assert_eq!(continuation.effective_prompt(), effective);

        // THE OLD SPELLING still arrives and still means a prefix.
        let legacy = parse(serde_json::json!({
            "role": "reviewer",
            "prompt": prompt,
            "compactionPrompt": prefix,
        }));
        assert_eq!(legacy.prompt_prefix.as_deref(), Some(prefix));
        assert_eq!(legacy.effective_prompt(), effective);

        // And the TypeScript end of the same wire contract agrees about the
        // name, so a reader of the SDK is not sent looking for a compaction
        // surface that the server does not have. Included from source for the
        // same reason `crates/ah-cli/src/editor.rs` includes the VS Code
        // manifest: the two ends of a contract that can disagree should fail a
        // test rather than a user.
        const SDK_TYPES: &str = include_str!("../../../../js-libs/sdk/src/index.ts");
        assert!(
            SDK_TYPES.contains("promptPrefix?: string;"),
            "the SDK's SpawnSessionRequest must declare `promptPrefix`"
        );
        assert!(
            SDK_TYPES.contains("@deprecated The former name of {@link promptPrefix}"),
            "the SDK must keep `compactionPrompt` documented as the former name, so an older \
             caller reading it learns what it actually does"
        );
    }
}
