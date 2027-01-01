// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task management REST API endpoints
//!
//! A **Task** is the user's unit of work - what the user wants to achieve.
//! Tasks may spawn one or more **Sessions** (individual agent runs).
//!
//! The POST /api/v1/tasks endpoint creates a task and immediately spawns
//! session(s) based on the task executor configuration:
//!
//! - **Native executor** (default): Creates sessions directly with the designated agent(s).
//!   Multiple sessions may be created if `agents` contains multiple entries or if
//!   any entry has `count > 1`.
//!
//! - **Agent-harbor executor**: Starts the loop driver in the background. The
//!   loop driver creates task-scoped sessions for the selected strategy.
//!
//! See: specs/Long-Horizon-Task-Execution.md for the Task/Session model.

use crate::config::{DeploymentMode, ExecutionConfig};
use crate::error::{ServerError, ServerResult};
use crate::fleet_assignment::{
    AvailableHost, FleetAssignmentError, HostRegistry, MockHostRegistry, assign_fleet,
};
use crate::handlers::agentharborfs::require_agentharborfs_branch_access;
use crate::handlers::context_files::CONTEXT_FILE_LIMIT;
use crate::handlers::sessions::{
    legacy_session_material_exists, load_session_events, load_session_events_batch,
    public_session_event_json, require_tenant_session,
};
use crate::models::InternalSession;
use crate::sandbox_defaults::resolve_sandbox_defaults_for_host;
use crate::state::AppState;
use crate::workspace_files::{Links, WorkspaceFiles};
use ah_core::task_executor::TaskExecutor as _;
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_executor_control_proto::PullRpcRequest;
use ah_local_db::{
    CreateTaskParams, SessionRecord, TaskFilter, TaskId, TaskLaunchParamsRecord,
    TaskLaunchParamsStore, TaskStore, TeamContext, TenantContext, UpdateTaskParams,
};
use ah_rest_api_contract::execution_profiles::LaunchCallerKind;
use ah_rest_api_contract::{
    AgentChoice, CreateLongHorizonTaskRequest, CreateLongHorizonTaskResponse, CreateTaskRequest,
    CreateTaskResponse, FilterQuery, FleetAssignment, ListAgentHarborFsBranchesQuery, LlmApiStyle,
    LlmProviderConfig, LongHorizonTaskListResponse, LongHorizonTaskResponse, PauseTaskRequest,
    ResumeTaskRequest, Session, SessionEvent, SessionLinks, SessionLogLevel, SessionStatus,
    SnapshotDiffFileStat, TaskControlAffectedSession, TaskControlFailedSession,
    TaskControlResponse, TaskControlSkippedSession, TaskControlStatus, TaskDiffResponse,
    TaskExecutorEngineConfig, TaskFilterQuery, TaskInfo, TaskLinks, TaskSessionsResponse, VcsInfo,
    WorkspaceInfo, redact_remote_url,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
};
use futures::{Stream, StreamExt, stream};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::path::Path as FilePath;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;

// =============================================================================
// Workspace Path Validation
// =============================================================================

fn loop_driver_agent_for_choices(agents: &[AgentChoice]) -> AgentSoftware {
    agents.first().map(|agent| agent.agent.software).unwrap_or(AgentSoftware::Codex)
}

fn loop_driver_model_for_choices(agents: &[AgentChoice]) -> Option<String> {
    agents
        .first()
        .map(|agent| agent.model.trim())
        .filter(|model| !model.is_empty() && *model != "default")
        .map(ToOwned::to_owned)
}

fn loop_driver_task_title_from_labels(
    labels: &std::collections::HashMap<String, String>,
) -> Option<String> {
    ["agentHarbor.taskTitle", "agentHarborTaskTitle"]
        .into_iter()
        .filter_map(|key| labels.get(key))
        .map(|title| title.trim())
        .find(|title| !title.is_empty())
        .map(ToOwned::to_owned)
}

/// The most a sealed credential projection's envelope may carry, hex digits.
const MAX_CREDENTIAL_PROJECTION_ENVELOPE_HEX: usize = 64 * 1024;

/// Remove the sealed credential projection a client sent as the
/// [`ah_executor_control_proto::CREDENTIAL_PROJECTION_LABEL`] label and return
/// it, validated for shape only: the server cannot open it (it is addressed to
/// the executor's vault device) and never tries. The label is removed so the
/// ciphertext is not persisted with the task's labels or echoed to clients.
fn take_credential_projection(
    labels: &mut HashMap<String, String>,
) -> Result<Option<ah_executor_control_proto::SealedCredentialProjection>, String> {
    let Some(raw) = labels.remove(ah_executor_control_proto::CREDENTIAL_PROJECTION_LABEL) else {
        return Ok(None);
    };
    let projection: ah_executor_control_proto::SealedCredentialProjection =
        serde_json::from_str(&raw).map_err(|_| {
            "the credential projection label is not a sealed projection".to_string()
        })?;
    let plain = |value: &str| {
        !value.is_empty() && value.len() <= 64 && value.chars().all(|c| c.is_ascii_alphanumeric())
    };
    if !plain(&projection.device_id) || !plain(&projection.context) {
        return Err("the credential projection names an invalid device or context".to_string());
    }
    if projection.envelope.is_empty()
        || projection.envelope.len() > MAX_CREDENTIAL_PROJECTION_ENVELOPE_HEX
        || !projection.envelope.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err("the credential projection envelope is not bounded hex".to_string());
    }
    Ok(Some(projection))
}

/// `execute` with the sealed projection (if any) attached. The executor opens
/// it before the agent runs; nothing on the server reads it.
fn with_credential_projection(
    mut execute: PullRpcRequest,
    projection: Option<&ah_executor_control_proto::SealedCredentialProjection>,
) -> PullRpcRequest {
    if let (
        PullRpcRequest::ExecuteAgent {
            credential_projection,
            ..
        },
        Some(projection),
    ) = (&mut execute, projection)
    {
        *credential_projection = Some(Box::new(projection.clone()));
    }
    execute
}

fn session_role_from_labels(labels: &HashMap<String, String>) -> Option<String> {
    labels
        .get("sdk.role")
        .or_else(|| labels.get("role"))
        .map(|role| role.trim())
        .filter(|role| !role.is_empty())
        .map(ToOwned::to_owned)
}

fn requested_hosted_executor_id(labels: &HashMap<String, String>) -> Option<&str> {
    ["agentHarbor.executorId", "agentHarborExecutorId"]
        .into_iter()
        .filter_map(|key| labels.get(key))
        .map(String::as_str)
        .map(str::trim)
        .find(|value| !value.is_empty())
}

/// The session a hosted BYO task runs on its organization's executor, as the
/// server caches and serves it. Placement and persistence are
/// [`crate::hosted_placement::place_session`]'s.
///
/// `priority` is the level the session starts at, resolved by the caller with
/// [`crate::models::creation_priority`] (`specs/Inbox-Prioritization.md`), and
/// `origin_front_end` the front-end it records as its origin, resolved with
/// [`crate::models::creation_origin_front_end`] (FES-AREQ10).
pub(crate) fn hosted_task_session(
    session_id: &str,
    request: &CreateTaskRequest,
    agent: &AgentChoice,
    priority: ah_domain_types::SessionPriority,
    origin_front_end: &ah_domain_types::OriginFrontEnd,
) -> InternalSession {
    let session_id = session_id.to_string();
    let now = chrono::Utc::now();
    let mut agent = agent.clone();
    agent.count = 1;
    let status = SessionStatus::Queued;
    InternalSession {
        created_from_request: true,
        extensions_request: crate::models::StoredExtensionsRequest::from_task_request(
            request.extensions.as_ref(),
        ),
        manager_request: request.manager.clone(),
        provisioned_workspace_cleanup: None,
        session: Session {
            cost: None,
            id: session_id.clone(),
            org_id: request.org_id.clone(),
            project_id: request.project_id.clone(),
            task: TaskInfo {
                prompt: request.prompt.clone(),
                attachments: HashMap::new(),
                labels: request.labels.clone(),
            },
            agent,
            runtime: request.runtime.clone(),
            workspace: WorkspaceInfo {
                branch_id: None,
                continuous_snapshots: Some(crate::auto_snapshot::requested_continuous_snapshots(
                    request.working_copy_mode.as_deref().unwrap_or("in_place"),
                )),
                transport: None,
                snapshot_provider: request
                    .working_copy_mode
                    .clone()
                    .unwrap_or_else(|| "in_place".to_string()),
                snapshot_preference: request
                    .workspace
                    .as_ref()
                    .map(|workspace| workspace.snapshot_preference.clone())
                    .unwrap_or_default(),
                mount_path: request.workspace_path.clone().unwrap_or_else(|| ".".to_string()),
                host: None,
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: VcsInfo {
                repo_url: request.repo.url.as_ref().and_then(|url| redact_remote_url(url.as_str())),
                branch: request.repo.branch.clone(),
                commit: request.repo.commit.clone(),
            },
            sandbox: request.sandbox.clone(),
            // Hosted BYO rejects request-supplied credentials before this
            // session is built. Agent credentials remain on the operator host.
            llm_provider: None,
            status: status.clone(),
            created_at: now,
            updated_at: now,
            started_at: None,
            ended_at: None,
            parent_session_ids: request.parent_session_id.iter().cloned().collect(),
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
            priority,
            origin_front_end: origin_front_end.clone(),
            allowed_tools: request.allowed_tools.clone(),
        },
        logs: Vec::new(),
        events: vec![SessionEvent::status(status, now.timestamp_millis() as u64)],
        observed_timeline: None,
        output: None,
        fleet_assignment: None,
        completion_criteria: request.completion_criteria.clone(),
    }
}

/// The refusal of `taskExecutor.engine: "agent-harbor"` in a hosted deployment.
///
/// That engine runs the TypeScript loop driver (`packages/loop-driver`) inside
/// this server process, which a hosted deployment never does: it would run a
/// tenant's orchestration on the hosted server itself. It is also superseded:
/// what it did lives in the workflow commands and the `ah-lib` workflow library
/// (`Long-Horizon-Task-Execution.md` §"TypeScript Loop Driver (Orchestration)").
/// It is not ported to executors.
pub(crate) const AGENT_HARBOR_ENGINE_NOT_HOSTED: &str = "taskExecutor.engine \"agent-harbor\" \
     runs the in-server TypeScript loop driver, which a hosted deployment never runs: its sessions \
     run only on your organization's executors. The loop driver is superseded by the workflow \
     commands (`ah implement`, `ah plan`, `ah spec`, `ah research`, `ah review`) and the ah-lib \
     workflow library (ah-lib/workflows, ah-lib/loops). Submit a hosted task with \
     taskExecutor.engine \"native\" or \"manager-harness\"";

/// The repository a task runs in, as the caller organization's catalog `repos`
/// row (Enabled-Practices EP1): the row whose `root_path` is the task's
/// `workspace_path`, else the one whose `remote_url` is its `repo.url`
/// (compared without a trailing `/` or `.git`). Recorded on the task's
/// sessions, so their configuration resolution merges that repository's DB
/// repo layer (`specs/Configuration.md` §"Database layers"). `None` when no row
/// of the caller's scope matches: the session then has no repository layer.
async fn task_repository_id(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &TeamContext,
    request: &CreateTaskRequest,
) -> ServerResult<Option<i64>> {
    let store = ah_local_db::RepoStore::for_database(state.db.as_ref(), tenant_ctx)
        .with_team(team_ctx.team().cloned())
        .with_org_level_access(true);
    if let Some(path) = request.workspace_path.as_deref().filter(|p| !p.is_empty()) {
        if let Some(repo) = store.get_by_root_path(path).await? {
            return Ok(Some(repo.id));
        }
    }
    let Some(url) = request.repo.url.as_ref() else {
        return Ok(None);
    };
    fn normalized(url: &str) -> &str {
        let url = url.trim_end_matches('/');
        url.strip_suffix(".git").unwrap_or(url)
    }
    let wanted = normalized(url.as_str());
    Ok(store
        .list()
        .await?
        .into_iter()
        .find(|repo| repo.remote_url.as_deref().is_some_and(|remote| normalized(remote) == wanted))
        .map(|repo| repo.id))
}

/// What a session starts with that the request may leave to its parent
/// (`parentSessionId`): its priority ([`crate::models::creation_priority`])
/// and its origin ([`crate::models::creation_origin_front_end`]).
struct CreationDefaults<'a> {
    priority: ah_domain_types::SessionPriority,
    origin_front_end: &'a ah_domain_types::OriginFrontEnd,
}

/// The durable row of a session `POST /api/v1/tasks` creates. `repo_id` is the
/// task's catalog repository ([`task_repository_id`]).
fn task_session_record(
    session_id: &str,
    task_id: &str,
    request: &CreateTaskRequest,
    agent: Option<&AgentChoice>,
    is_executor_startup_anchor: bool,
    defaults: CreationDefaults<'_>,
    repo_id: Option<i64>,
) -> SessionRecord {
    let CreationDefaults {
        priority,
        origin_front_end,
    } = defaults;
    ah_local_db::SessionRecord {
        id: session_id.to_string(),
        task_id: Some(task_id.to_string()),
        role: if is_executor_startup_anchor {
            Some("startup".to_string())
        } else {
            session_role_from_labels(&request.labels)
        },
        project_id: request.project_id.clone(),
        repo_id,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: if is_executor_startup_anchor {
            "running".to_string()
        } else {
            "queued".to_string()
        },
        log_path: None,
        workspace_path: request.workspace_path.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
        ended_at: None,
        agent_config: agent.map(|a| serde_json::to_string(a).unwrap_or_default()),
        runtime_config: None,
        // Spelled by the shared type rather than by hand. `Some("[]")` was
        // a second spelling of `SpawnParentage::Detached`, which now writes
        // no column at all, and two spellings of one fact is how the
        // projection merge in `models.rs` came to compare the column
        // against a literal that had stopped matching.
        //
        // The task's `parentSessionId` is recorded here, in the first durable
        // row, exactly as the session store records it (`models.rs`: the
        // session's parent and the session it forks from): this row replaces
        // the store's on conflict, and the lineage it carries is what a later
        // launch from a named starting point inherits its history from
        // (`specs/Named-Starting-Points.md` NSP-AREQ12). Written as `Detached`,
        // the lineage was missing until the executor next persisted the
        // session, so a launch under this session in that window read no
        // history from its ancestors.
        parent_session_ids: ah_local_db::SpawnParentage::from_ids(
            &request.parent_session_id.iter().cloned().collect::<Vec<_>>(),
        )
        .encode(),
        continues_from: None,
        forked_from_session_id: request.parent_session_id.clone(),
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority,
        origin_front_end: origin_front_end.clone(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// The launch parameters of a session `POST /api/v1/tasks` creates.
///
/// The repository URL is stored without credentials (specs/Session-Analytics.md);
/// the executor reads it back only as repository identity, never to clone.
pub(crate) fn task_launch_params(
    session_id: &str,
    request: &CreateTaskRequest,
    agent: Option<&AgentChoice>,
) -> TaskLaunchParamsRecord {
    TaskLaunchParamsRecord {
        id: 0, // Will be set by database
        session_id: session_id.to_string(),
        prompt: request.prompt.clone(),
        repo_url: request.repo.url.as_ref().and_then(|url| redact_remote_url(url.as_str())),
        branch: request.repo.branch.clone(),
        commit: request.repo.commit.clone(),
        delivery: request.delivery.as_ref().map(|d| serde_json::to_string(d).unwrap_or_default()),
        instances: agent.map(|a| a.count as i64),
        labels: if request.labels.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&request.labels).unwrap_or_default())
        },
        browser_automation: 1, // Default enabled
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: None,
    }
}

/// Place one session of a hosted task on the organization's executor.
#[allow(clippy::too_many_arguments)]
async fn place_hosted_task_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    request: &CreateTaskRequest,
    agent: &AgentChoice,
    session_id: &str,
    team: Option<&ah_local_db::TeamId>,
    executor_id: &str,
    execute: PullRpcRequest,
    repo_id: Option<i64>,
    workspace_uid: Option<&str>,
) -> ServerResult<crate::hosted_placement::HostedByoExecutionJob> {
    let priority = crate::models::creation_priority(state.session_store.as_ref(), request)
        .await
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    let origin_front_end =
        crate::models::creation_origin_front_end(state.session_store.as_ref(), request)
            .await
            .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    // Before the session exists or is dispatched, as on a server that runs its
    // own sessions (`DatabaseSessionStore::create_sessions_bound`).
    Box::pin(crate::admission::record_manager_sessions(
        &state.db,
        tenant_ctx.org_id().as_ref(),
        task_id,
        &[session_id.to_string()],
    ))
    .await
    .map_err(ServerError::Internal)?;
    crate::hosted_placement::place_session(
        state,
        tenant_ctx,
        crate::hosted_placement::PlacedSession {
            internal: hosted_task_session(session_id, request, agent, priority, &origin_front_end),
            record: task_session_record(
                session_id,
                task_id,
                request,
                Some(agent),
                false,
                CreationDefaults {
                    priority,
                    origin_front_end: &origin_front_end,
                },
                repo_id,
            ),
            launch_params: Some(task_launch_params(session_id, request, Some(agent))),
            task_id: Some(task_id.to_string()),
            team: team.cloned(),
            executor_id: executor_id.to_string(),
            request: execute,
            // The task request's Extension selection shapes the session's
            // assembled prompt, which is assembled and recorded as it is
            // placed (Enabled-Practices EP2).
            extensions_request: request.extensions.clone(),
            workspace_uid: workspace_uid.map(str::to_string),
        },
    )
    .await
}

/// Record that `session_id` of `task_id` runs for catalog workspace `uid`
/// (WA1), in the organization's signed transaction.
async fn record_task_workspace_reference(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    session_id: &str,
    uid: &str,
) -> ServerResult<()> {
    let mut tx = state.db.begin_tenant_tx(tenant_ctx.org_id().as_ref()).await?;
    ah_local_db::WorkspaceReferences::record_task_workspace(
        tx.as_mut(),
        task_id,
        &[session_id.to_string()],
        uid,
    )
    .await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    Ok(())
}

/// Undo a hosted task this request could not finish creating: its placed
/// sessions are withdrawn (never dispatched, here or by a recovering replica)
/// and the task ends `failed` rather than `queued` forever.
async fn abandon_hosted_task(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    jobs: &[crate::hosted_placement::HostedByoExecutionJob],
) {
    for job in jobs {
        crate::hosted_placement::withdraw_placement(state, tenant_ctx, job.session_id()).await;
    }
    if let Err(err) = TaskStore::for_database(state.db.as_ref(), tenant_ctx)
        .update(
            &TaskId(task_id.to_string()),
            &UpdateTaskParams {
                status: Some("failed".to_string()),
                workspace_path: None,
            },
        )
        .await
    {
        tracing::error!(task_id, error = %err, "failed to fail an abandoned hosted task");
    }
}

/// The SDK environment (`AH_SDK_TOKEN`, `AH_SDK_BASE_URL`) of a task
/// executor's launch. The executor runs as its startup anchor session
/// (`anchor_session_id`, the session its events fan out to), so the token is
/// minted for that session's launch and carries the session claim
/// (`specs/Task-Orchestration-SDK.md` § "Authentication and scope", "The
/// session claim"); a deep-research ask the executor's manager makes is then
/// attributed to it. With no anchor session the token carries no claim.
fn executor_launch_sdk_environment(
    state: &AppState,
    task_id: &str,
    tenant_ctx: &TenantContext,
    anchor_session_id: Option<&str>,
) -> ServerResult<Vec<(String, String)>> {
    let sdk_base_url = crate::sdk_auth::sdk_base_url_for_state(state).ok_or_else(|| {
        ServerError::Internal(
            "Cannot mint manager SDK token without a resolvable REST server port".to_string(),
        )
    })?;
    let org_id = Some(tenant_ctx.org_id().as_ref());
    match anchor_session_id {
        Some(session_id) => crate::sdk_auth::manager_sdk_environment_for_session_launch(
            &state.sdk_tokens,
            task_id,
            org_id,
            session_id,
            &sdk_base_url,
        ),
        None => crate::sdk_auth::manager_sdk_environment_for_tenant(
            &state.sdk_tokens,
            task_id,
            org_id,
            &sdk_base_url,
        ),
    }
}

async fn create_executor_startup_anchor_session(
    state: &AppState,
    task_id: &str,
    request: &CreateTaskRequest,
    executor_label: &str,
    team: Option<&ah_local_db::TeamId>,
) -> ServerResult<Vec<String>> {
    let priority = crate::models::creation_priority(state.session_store.as_ref(), request)
        .await
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    let origin_front_end =
        crate::models::creation_origin_front_end(state.session_store.as_ref(), request)
            .await
            .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    let session_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let now_ms = now.timestamp_millis() as u64;
    let status_event = SessionEvent::status(SessionStatus::Running, now_ms);

    let mut agent = request.agents.first().cloned().unwrap_or_else(|| AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "default".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    });
    agent.count = 1;

    let workspace_path = request.workspace_path.clone().unwrap_or_else(|| ".".to_string());
    let mut labels = request.labels.clone();
    labels.insert("sdk.role".to_string(), "startup".to_string());

    let internal_session = InternalSession {
        created_from_request: true,
        extensions_request: crate::models::StoredExtensionsRequest::from_task_request(
            request.extensions.as_ref(),
        ),
        manager_request: request.manager.clone(),
        provisioned_workspace_cleanup: None,
        session: Session {
            cost: None,
            id: session_id.clone(),
            org_id: request.org_id.clone(),
            project_id: request.project_id.clone(),
            task: TaskInfo {
                prompt: request.prompt.clone(),
                attachments: HashMap::new(),
                labels,
            },
            agent,
            runtime: request.runtime.clone(),
            workspace: WorkspaceInfo {
                branch_id: None,
                continuous_snapshots: Some(crate::auto_snapshot::requested_continuous_snapshots(
                    request.working_copy_mode.as_deref().unwrap_or("in_place"),
                )),
                transport: None,
                snapshot_provider: request
                    .working_copy_mode
                    .clone()
                    .unwrap_or_else(|| "in_place".to_string()),
                snapshot_preference: request
                    .workspace
                    .as_ref()
                    .map(|workspace| workspace.snapshot_preference.clone())
                    .unwrap_or_default(),
                mount_path: workspace_path,
                host: None,
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: VcsInfo {
                repo_url: request.repo.url.as_ref().and_then(|url| redact_remote_url(url.as_str())),
                branch: request.repo.branch.clone(),
                commit: request.repo.commit.clone(),
            },
            sandbox: request.sandbox.clone(),
            llm_provider: request.llm_provider.clone(),
            status: SessionStatus::Running,
            created_at: now,
            updated_at: now,
            started_at: Some(now),
            ended_at: None,
            parent_session_ids: vec![],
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
                self_link: format!("/api/v1/sessions/{}", session_id),
                events: format!("/api/v1/sessions/{}/events", session_id),
                logs: format!("/api/v1/sessions/{}/logs", session_id),
            },
            priority,
            origin_front_end: origin_front_end.clone(),
            allowed_tools: request.allowed_tools.clone(),
        },
        logs: vec![],
        events: vec![status_event],
        observed_timeline: None,
        output: None,
        fleet_assignment: None,
        completion_criteria: None,
    };

    state
        .session_store
        .cache_persisted_session_for_team(internal_session, Some(task_id.to_string()), team)
        .await
        .map_err(|e| {
            tracing::error!(
                error = %e,
                task_id = %task_id,
                executor = executor_label,
                "Failed to create executor startup anchor session"
            );
            ServerError::Internal(format!(
                "Failed to create {executor_label} startup anchor session: {e}"
            ))
        })?;

    Ok(vec![session_id])
}

/// Validate that a workspace path is within allowed prefixes.
///
/// Returns Ok if the path is allowed, or an error message if not.
pub fn validate_workspace_path(
    workspace_path: &str,
    config: &ExecutionConfig,
) -> Result<(), String> {
    let normalized = normalize_workspace_path_buf(workspace_path)?;

    // If no prefixes are configured, all paths are allowed
    let Some(ref prefixes) = config.allowed_workspace_prefixes else {
        return Ok(());
    };

    // Check component boundaries, not raw string prefixes, so a prefix such as
    // `/workspaces/tenant-a` does not also allow `/workspaces/tenant-a-evil`.
    for prefix in prefixes {
        let normalized_prefix = normalize_path_for_validation(prefix)?;
        if normalized.starts_with(&normalized_prefix) {
            return Ok(());
        }
    }

    Err(format!(
        "Workspace path '{}' is not within any of the allowed prefixes: {:?}",
        workspace_path, prefixes
    ))
}

pub(crate) fn normalize_workspace_path_buf(workspace_path: &str) -> Result<PathBuf, String> {
    let path = FilePath::new(workspace_path);

    // Must be an absolute path
    if !path.is_absolute() {
        return Err(format!(
            "Workspace path '{}' must be an absolute path",
            workspace_path
        ));
    }

    normalize_path_for_validation(path)
}

fn normalize_path_for_validation(path: &FilePath) -> Result<PathBuf, String> {
    // Resolve the path to handle .. and . components. Use canonicalize only
    // when the path exists; for not-yet-created workspaces, canonicalize the
    // nearest existing ancestor and append the normalized suffix. This keeps
    // macOS `/var` and `/private/var` spellings comparable without requiring
    // the leaf directory to exist first.
    let normalized = normalize_path_components(path)?;
    if normalized.exists() {
        return Ok(dunce::canonicalize(&normalized).unwrap_or(normalized));
    }

    canonicalize_existing_ancestor(&normalized)
}

fn canonicalize_existing_ancestor(path: &FilePath) -> Result<PathBuf, String> {
    let mut ancestor = path;
    let mut suffix = Vec::new();

    while !ancestor.exists() {
        let Some(file_name) = ancestor.file_name() else {
            return Ok(path.to_path_buf());
        };
        suffix.push(file_name.to_os_string());
        ancestor = ancestor
            .parent()
            .ok_or_else(|| "Path traversal above root not allowed".to_string())?;
    }

    let mut canonical = dunce::canonicalize(ancestor).unwrap_or_else(|_| {
        normalize_path_components(ancestor).unwrap_or_else(|_| ancestor.to_path_buf())
    });
    for component in suffix.iter().rev() {
        canonical.push(component);
    }
    Ok(canonical)
}

/// Manually normalize path components when the path doesn't exist.
fn normalize_path_components(path: &FilePath) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();

    for component in path.components() {
        match component {
            std::path::Component::RootDir => {
                normalized.push(std::path::MAIN_SEPARATOR_STR);
            }
            std::path::Component::Normal(c) => {
                normalized.push(c);
            }
            std::path::Component::ParentDir => {
                // Pop the last component, but don't go above root
                if !normalized.pop() {
                    return Err("Path traversal above root not allowed".to_string());
                }
            }
            std::path::Component::CurDir => {
                // Skip . components
            }
            std::path::Component::Prefix(prefix) => {
                // Windows drive prefix (e.g., C:) — must be preserved
                normalized.push(prefix.as_os_str());
            }
        }
    }

    Ok(normalized)
}

async fn require_tenant_parent_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    parent_session_id: &str,
) -> ServerResult<()> {
    let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
    state
        .session_store
        .get_session_for_tenant(
            parent_session_id,
            tenant_ctx.org_id().as_ref(),
            allow_unscoped,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up parent session: {e}")))?
        .ok_or_else(|| ServerError::SessionNotFound(parent_session_id.to_string()))?;
    Ok(())
}

fn rest_server_port_for_task_callbacks(state: &AppState) -> Option<u16> {
    rest_server_port_from_sources(
        state.server_port,
        state.config.bind_addr.port(),
        std::env::var("AH_SERVER_PORT").ok().and_then(|s| s.parse().ok()),
    )
}

fn rest_server_port_from_sources(
    state_port: Option<u16>,
    bind_port: u16,
    env_port: Option<u16>,
) -> Option<u16> {
    state_port.or(env_port).or_else(|| (bind_port != 0).then_some(bind_port))
}

// =============================================================================
// Fleet Host Registry
// =============================================================================

/// Get the host registry from AppState for fleet assignment.
///
/// Returns a reference to the dynamic host registry, which is pre-populated
/// with standard multi-OS hosts by default and can be updated at runtime
/// via register/unregister calls (e.g., from QUIC enrollment or E2E tests).
fn get_host_registry(state: &AppState) -> &dyn HostRegistry {
    state.host_registry.as_ref()
}

fn tenant_visible_host(host: &AvailableHost, state: &AppState, tenant_ctx: &TenantContext) -> bool {
    state.config.deployment_mode == DeploymentMode::SingleUser
        || host.org_id.as_deref() == Some(tenant_ctx.org_id().as_str())
}

/// The API dialect the agents on `request` speak.
///
/// Used when an operator's `execution.default_llm_provider_url` is injected as
/// a task's provider: the endpoint is one URL, but which dialect the agent will
/// POST to it is the AGENT's property, so it has to be read off the request
/// rather than assumed.
///
/// A request whose agents disagree, or that names none, keeps the historical
/// default. Anthropic is the right fallback there for the same reason it is the
/// daemon's default agent: an unnamed agent is Claude.
fn default_api_style_for_request(request: &CreateTaskRequest) -> LlmApiStyle {
    // "Do they all say the same thing?", not "are the styles they listed
    // adjacent-distinct?". `dedup` only collapses ADJACENT equals, so a
    // `[claude, codex, claude]` request would have been three entries and a
    // `[claude, claude, codex]` request two — making whether two agents
    // "disagree" depend on the order the caller happened to list them in.
    let mut styles = request
        .agents
        .iter()
        .map(|agent| default_api_style_for_agent(agent.agent.software));
    let Some(first) = styles.next() else {
        return LlmApiStyle::Anthropic;
    };
    if styles.all(|style| style == first) {
        first
    } else {
        LlmApiStyle::Anthropic
    }
}

/// The API dialect `software` speaks to a provider endpoint.
fn default_api_style_for_agent(software: AgentSoftware) -> LlmApiStyle {
    match software {
        AgentSoftware::Claude => LlmApiStyle::Anthropic,
        AgentSoftware::Codex
        | AgentSoftware::Opencode
        | AgentSoftware::Grok
        | AgentSoftware::Qwen
        | AgentSoftware::Goose
        | AgentSoftware::Copilot => LlmApiStyle::OpenAi,
        // Everything else keeps the historical default rather than guessing:
        // a wrong style is worse than the one every caller already got.
        _ => LlmApiStyle::Anthropic,
    }
}

/// Reject any attempt to put the server's in-process provenance marker on the
/// public task wire, independent of the submitted value's JSON type.
///
/// `LlmProviderConfig` itself skips this field during deserialization so every
/// other typed request/persistence boundary is non-forgeable. This explicit
/// check gives the task endpoint a useful fixed diagnostic instead of silently
/// accepting metadata that can never take effect.
fn request_claims_server_owned_provider_provenance(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|body| {
            body.get("llmProvider")
                .and_then(serde_json::Value::as_object)
                .map(|provider| provider.contains_key("apiKeyIsPlaceholder"))
        })
        .unwrap_or(false)
}

/// A top-level create-task key that was aiming at `budget` and missed (M27).
///
/// The typed `budget` field closes the misspelling door for everything inside
/// the object and `refuse_unknown_agent_harbor_labels` closes it for the label
/// namespace. This closes the one that is left: serde drops unknown fields on
/// `CreateTaskRequest`, so `{"budgt": {...}}` deserializes cleanly into an
/// UNCAPPED task — the same silent-ignore failure, one level up.
///
/// Read off the raw body rather than solved with `deny_unknown_fields` on the
/// whole request: several generations of client send fields this server has
/// since dropped, and turning every one of those into a `400` is a
/// compatibility break with nothing to do with spend. The rule is therefore
/// narrow and names exactly what it protects.
fn misspelled_budget_field_in(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|body| body.as_object().cloned())
        .and_then(|object| {
            object
                .keys()
                .find(|key| crate::budget::looks_like_a_misspelled_budget_field(key))
                .cloned()
        })
}

/// Whether a create-task body still sends the per-task Extension overrides
/// under their retired top-level key `extras`.
///
/// The key is `extensions` since the Extensions rebrand
/// (`milestones/2026-09-25-Extensions.milestones.org`, M5), with no read alias:
/// serde drops unknown fields on `CreateTaskRequest`, so without this check an
/// old client's `{"extras": {"without": [...]}}` would launch the task with the
/// Extensions it asked to remove, and tell it nothing.
fn request_uses_retired_extras_key(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .is_some_and(|body| task_payload_uses_retired_extras_key(&body))
}

/// [`request_uses_retired_extras_key`] for a task request already parsed as
/// JSON: a scheduled task's payload and an Extension's schedule template are
/// refused the same way, so neither launches without the Extensions it names.
pub(crate) fn task_payload_uses_retired_extras_key(payload: &serde_json::Value) -> bool {
    payload.get("extras").is_some()
}

/// The refusal [`request_uses_retired_extras_key`] answers with.
pub(crate) const RETIRED_EXTRAS_KEY_REFUSAL: &str = "the per-task Extension overrides are the field \"extensions\"; \"extras\" is its retired \
     name and is not read";

// =============================================================================
// Task Endpoints
// =============================================================================

/// Validate a task's sub-session launch envelope before anything is created.
///
/// The envelope turns into launcher flags on the HOST that executes the
/// sub-sessions — `--home-isolation host`, `--account`, the sandbox switch — so
/// it is the same kind of decision as an ACP launch command: the operator's,
/// on their own machine. A multi-tenant deployment refuses it from a tenant for
/// the same reason it refuses tenant-supplied launch commands
/// ([`reject_tenant_supplied_acp_launch_commands`]); everywhere else a
/// malformed envelope is refused rather than half-applied.
fn validate_sub_session_launch(
    request: &CreateTaskRequest,
    deployment_mode: DeploymentMode,
) -> ServerResult<()> {
    let Some(envelope) = request.sub_session_launch.as_ref() else {
        return Ok(());
    };
    if deployment_mode == DeploymentMode::MultiTenant {
        return Err(ServerError::BadRequest(
            "subSessionLaunch is an operator launch decision and is not accepted from a tenant \
             of a multi-tenant deployment"
                .to_string(),
        ));
    }
    envelope.validate().map_err(ServerError::BadRequest)
}

/// Refuse a tool allow-list the launch could not enforce
/// (`CreateTaskRequest::allowed_tools`, `specs/REST-Service/API.md` §
/// "Per-task tool allow-list").
///
/// Every agent the task names must have a launcher that maps the list
/// (`AgentSoftware::supports_tool_allow_list`), and the task must name one:
/// an empty `agents` list is resolved later to defaults this check cannot
/// see. A blank entry is refused too. Refusing here, before any row exists,
/// is what keeps a list from being accepted and then ignored, which would run
/// the agent with every tool of its CLI.
pub(crate) fn validate_allowed_tools(
    request: &CreateTaskRequest,
    placed_on_executor: bool,
) -> ServerResult<()> {
    let Some(tools) = &request.allowed_tools else {
        return Ok(());
    };
    // Only this server's own native launch carries the list to the agent
    // (`executor::allowed_tools_cli_args`). A session placed on an enrolled
    // executor is launched there from `PullRpcRequest::ExecuteAgent`, which
    // has no field for it, and an orchestrated engine (`agent-harbor`,
    // `manager-harness`) starts its sub-sessions itself; either would run the
    // agent with every tool, so both are refused until they carry the list.
    if placed_on_executor {
        return Err(ServerError::BadRequest(
            "allowedTools is not supported for a session placed on an enrolled executor: the \
             executor's launch does not carry it yet, and the agent would run with every tool"
                .into(),
        ));
    }
    let engine = request.task_executor.as_ref().map(|te| te.engine);
    if engine.is_some_and(|engine| engine != TaskExecutorEngineConfig::Native) {
        return Err(ServerError::BadRequest(
            "allowedTools is supported only for task_executor.engine 'native': an orchestrated \
             task's sub-sessions do not carry it, and their agents would run with every tool"
                .into(),
        ));
    }
    if let Some(blank) = tools.iter().find(|tool| tool.trim().is_empty()) {
        return Err(ServerError::BadRequest(format!(
            "allowedTools entries must be non-empty tool names (got {blank:?})"
        )));
    }
    if request.agents.is_empty() {
        return Err(ServerError::BadRequest(
            "allowedTools needs an explicit agent in agents[] whose launcher enforces it".into(),
        ));
    }
    if let Some(agent) = request
        .agents
        .iter()
        .find(|agent| !agent.agent.software.supports_tool_allow_list())
    {
        return Err(ServerError::BadRequest(format!(
            "allowedTools is not supported for agent '{}': its launcher cannot enforce a tool \
             allow-list",
            agent.agent.software.cli_arg()
        )));
    }
    Ok(())
}

/// Refuse an `agents[]` account choice the launch could not honour
/// (ACCP-AREQ2; `specs/REST-Service/API.md` § "Create Task / Session: the
/// account of a launch").
///
/// `settings.account` pins the entry's launch to an account (the REST
/// counterpart of `--account NAME`) and `settings.accountsStrategy` names a
/// selection strategy (`--accounts-strategy NAME`); at most one of them, and a
/// strategy must be one this server serves (`balanced`, `highest-limit`,
/// `round-robin`, or `auto` as the alias of `balanced`). Each refusal is a
/// `400` that says why, and the unknown-strategy one lists the served names.
///
/// Like the tool allow-list, only this server's own native launch carries the
/// choice to the agent (`executor::account_choice_cli_args`): a session placed
/// on an enrolled executor is launched there from a request with no field for
/// it, and an orchestrated engine starts its sub-sessions itself. Either would
/// run the agent on an account the caller did not choose, so a choice other
/// than the default is refused for them until they carry it.
pub(crate) fn validate_account_choice(
    request: &CreateTaskRequest,
    placed_on_executor: bool,
) -> ServerResult<()> {
    let engine_is_native = request
        .task_executor
        .as_ref()
        .is_none_or(|te| te.engine == TaskExecutorEngineConfig::Native);
    for (index, agent) in request.agents.iter().enumerate() {
        let choice = agent
            .account_choice()
            .map_err(|error| ServerError::BadRequest(format!("agents[{index}]: {error}")))?;
        let chose_something = !choice.cli_args().is_empty();
        if chose_something && placed_on_executor {
            return Err(ServerError::BadRequest(format!(
                "agents[{index}]: an account choice is not supported for a session placed on an \
                 enrolled executor: the executor's launch does not carry it yet, and the agent \
                 would run on an account you did not choose"
            )));
        }
        if chose_something
            && (agent.acp_stdio_launch_command.is_some()
                || agent.agent.software == AgentSoftware::Acp)
        {
            return Err(ServerError::BadRequest(format!(
                "agents[{index}]: an account choice is not supported for an agent launched over \
                 ACP: `ah acp client` has no account flags"
            )));
        }
        if chose_something && !engine_is_native {
            return Err(ServerError::BadRequest(format!(
                "agents[{index}]: an account choice is supported only for task_executor.engine \
                 'native': an orchestrated task's sub-sessions do not carry it"
            )));
        }
    }
    Ok(())
}

/// Refuse a `managerFeed` setting (`ah_domain_types::manager_feed_launch`)
/// that this launch must not carry. It names a process of the Manager's
/// proxy-fed baseline conversation (`specs/Manager-Agent.md` § "the proxy-fed
/// baseline host"), and only the Manager's own host sets it: from any other
/// caller it would let a client start, resume or fork a Claude Code
/// conversation by id. It is rendered only by this server's native launch of
/// Claude Code (`executor::manager_feed_cli_args`), so it is refused for
/// every other agent, for a session placed on an enrolled executor and for an
/// orchestrated engine, which would run the agent without it. A setting that
/// does not parse is refused saying why.
pub(crate) fn validate_manager_feed(
    request: &CreateTaskRequest,
    caller: LaunchCallerKind,
    placed_on_executor: bool,
) -> ServerResult<()> {
    let engine_is_native = request
        .task_executor
        .as_ref()
        .is_none_or(|te| te.engine == TaskExecutorEngineConfig::Native);
    for (index, agent) in request.agents.iter().enumerate() {
        let launch =
            ah_domain_types::manager_feed_launch::ManagerFeedLaunch::from_settings(&agent.settings)
                .map_err(|error| ServerError::BadRequest(format!("agents[{index}]: {error}")))?;
        if launch.is_none() {
            continue;
        }
        let refusal = if caller != LaunchCallerKind::Manager {
            Some("only the Manager's own launches may name a baseline conversation")
        } else if agent.agent.software != AgentSoftware::Claude
            || agent.acp_stdio_launch_command.is_some()
        {
            Some("a baseline conversation is a Claude Code conversation")
        } else if placed_on_executor {
            Some("a session placed on an enrolled executor is launched without it")
        } else if !engine_is_native {
            Some("an orchestrated task's sub-sessions are launched without it")
        } else {
            None
        };
        if let Some(refusal) = refusal {
            return Err(ServerError::BadRequest(format!(
                "agents[{index}]: settings.managerFeed is not supported here: {refusal}"
            )));
        }
    }
    Ok(())
}

/// Refuse a sandbox posture the launch could not enforce. An agent launched
/// as `ah acp client` gets no sandbox posture from its flags
/// (`executor::sandbox_posture_cli_args`), so the static mode, a read-only
/// workspace, a hidden path, an overlaid path and a read-only path are refused
/// for it, each by its name. With no agent named, the loop driver's default has
/// its own launcher ([`loop_driver_agent_for_choices`]). A hidden
/// or an overlaid path is applied by the static posture alone, so
/// `blacklist-paths` and `overlay-paths` need `mode: static`
/// (`ah_config_types::sandbox::path_lists_refusal`).
/// Each entry of the three lists must name one absolute
/// directory (`ah_config_types::sandbox::sandbox_path_entry_problem`).
/// Accepting any of these would run the agent with less confinement than the
/// task asked for.
pub(crate) fn validate_sandbox_posture(request: &CreateTaskRequest) -> ServerResult<()> {
    let Some(sandbox) = request.sandbox.as_ref() else {
        return Ok(());
    };
    // An orchestrated engine starts its sub-sessions itself, without the lists.
    let engine = request.task_executor.as_ref().map(|executor| executor.engine);
    if engine.is_some_and(|engine| engine != TaskExecutorEngineConfig::Native) {
        if let Some((_, why)) = ah_config_types::sandbox::path_lists_refusal(
            ah_config_types::sandbox::PathListLauncher::Neither("an orchestrated task"),
            &sandbox.blacklist_paths,
            &sandbox.overlay_paths,
        ) {
            return Err(ServerError::BadRequest(why));
        }
    }
    validate_sandbox_posture_for(sandbox, &request.agents)
}

/// Whether `agent` is launched as `ah acp client`, whose flags carry no sandbox
/// posture.
pub(crate) fn launches_through_acp(agent: &AgentChoice) -> bool {
    agent.acp_stdio_launch_command.is_some() || agent.agent.software == AgentSoftware::Acp
}

/// Why a launch of `agents` under `sandbox` on this host is refused for the
/// places it hides or overlays, or `None`
/// (`ah_config_types::sandbox::path_lists_refusal`).
///
/// Every session this server launches is judged by it where its launcher flags
/// are made (`executor::sandbox_extra_cli_args_for_session`): created,
/// scheduled, forked or resumed. The routes ask it earlier, before they make
/// anything.
pub(crate) fn path_lists_problem(
    sandbox: Option<&ah_rest_api_contract::SandboxConfig>,
    agents: &[AgentChoice],
) -> Option<String> {
    use ah_config_types::sandbox::{PathListLauncher, path_lists_refusal};
    let sandbox = sandbox?;
    let launcher = if agents.iter().any(launches_through_acp) {
        PathListLauncher::Neither("an agent launched over ACP")
    } else {
        PathListLauncher::of_this_host(sandbox.effective_mode())
    };
    path_lists_refusal(launcher, &sandbox.blacklist_paths, &sandbox.overlay_paths)
        .map(|(_, why)| why)
}

/// Why work under `sandbox` is refused for the sandbox profile it names, or
/// `None` ([`ah_core::agent_executor::server_sandbox_profile_refusal`]).
///
/// Asked wherever [`path_lists_problem`] is: by the routes before they make
/// anything, and where a session's launcher flags are made, for one stored
/// before the rule.
pub(crate) fn sandbox_profile_problem(
    sandbox: Option<&ah_rest_api_contract::SandboxConfig>,
) -> Option<String> {
    ah_core::agent_executor::server_sandbox_profile_refusal(sandbox?.profile.as_deref()?)
}

/// [`validate_sandbox_posture`] for `sandbox` and the agents it is asked for;
/// `POST /api/v1/sessions` asks it with its one agent.
pub(crate) fn validate_sandbox_posture_for(
    sandbox: &ah_rest_api_contract::SandboxConfig,
    agents: &[AgentChoice],
) -> ServerResult<()> {
    for (key, entries) in [
        ("blacklist-paths", &sandbox.blacklist_paths),
        ("overlay-paths", &sandbox.overlay_paths),
        ("ro-paths", &sandbox.ro_paths),
    ] {
        for entry in entries {
            if let Some(problem) = ah_config_types::sandbox::sandbox_path_entry_problem(key, entry)
            {
                return Err(ServerError::BadRequest(problem));
            }
        }
    }
    let lists = path_lists_problem(Some(sandbox), agents);
    let asked: Vec<&str> = [
        (
            sandbox.mode == Some(ah_rest_api_contract::SandboxMode::Static),
            "sandbox.mode \"static\"",
        ),
        (
            sandbox.read_only_workspace == Some(true),
            "sandbox.read-only-workspace",
        ),
        (!sandbox.ro_paths.is_empty(), "sandbox.ro-paths"),
    ]
    .into_iter()
    .filter_map(|(set, key)| set.then_some(key))
    .collect();
    let over_acp = agents.iter().find(|agent| launches_through_acp(agent));
    let others = over_acp.filter(|_| !asked.is_empty()).map(|agent| {
        format!(
            "{} is not supported for agent '{}' launched over ACP",
            asked.join(", "),
            agent.agent.software.cli_arg()
        )
    });
    // One answer, so that the static mode and a refused list are both named.
    let refused: Vec<String> = others.into_iter().chain(lists).collect();
    if refused.is_empty() {
        return Ok(());
    }
    Err(ServerError::BadRequest(refused.join("; ")))
}

/// Refuse a sandbox setting of a task that starts no agent.
///
/// A task keeps its sandbox on its first session, and everything started in
/// the task later (its operations and sub-sessions) is given that session's
/// copy. A native task with no agent instance has no first session: what it
/// asked for is recorded nowhere, and what it starts would run without it.
/// The orchestrated engines keep the sandbox on their own startup session, so
/// they are not concerned; nor is `mode: "dynamic"`, the default.
pub(crate) fn refuse_sandbox_settings_nobody_keeps(
    request: &CreateTaskRequest,
) -> ServerResult<()> {
    let Some(sandbox) = request.sandbox.as_ref() else {
        return Ok(());
    };
    let engine_is_native = request
        .task_executor
        .as_ref()
        .is_none_or(|te| te.engine == TaskExecutorEngineConfig::Native);
    if !engine_is_native || request.agents.iter().any(|agent| agent.count > 0) {
        return Ok(());
    }
    let lost: Vec<&str> = [
        (
            !sandbox.blacklist_paths.is_empty(),
            "sandbox.blacklist-paths",
        ),
        (!sandbox.overlay_paths.is_empty(), "sandbox.overlay-paths"),
        (!sandbox.ro_paths.is_empty(), "sandbox.ro-paths"),
        (!sandbox.rw_paths.is_empty(), "sandbox.rw-paths"),
        (
            sandbox.read_only_workspace == Some(true),
            "sandbox.read-only-workspace",
        ),
        (
            sandbox.mode == Some(ah_rest_api_contract::SandboxMode::Static),
            "sandbox.mode \"static\"",
        ),
    ]
    .into_iter()
    .filter_map(|(set, key)| set.then_some(key))
    .collect();
    if lost.is_empty() {
        return Ok(());
    }
    Err(ServerError::BadRequest(format!(
        "{} is not supported for a task without an agent: the setting is kept with the task's \
         first session, and this task starts none, so what it runs later would run without the \
         setting; the task was not created. Name an agent in agents[], or remove the setting",
        lost.join(", ")
    )))
}

/// Refuse a sandbox request that names `profile = "disabled"` together with
/// any other posture key: another `sandbox` key, or a top-level `sudo` (which
/// the task route folds into `sandbox.sudo`). `disabled` runs the agents
/// without a sandbox: the launcher gets `--no-sandbox` alone
/// (`executor::sandbox_extra_cli_args_for_session`), so a posture key beside it
/// (`allow-network`, `rw-paths`, `limits`, `sudo`, …) could never apply. Until
/// 2026-12-02 such keys were dropped without a word; the caller now learns
/// which keys conflict (`specs/REST-Service/API.md`, `sandbox.profile`).
/// `POST /api/v1/tasks` and `POST /api/v1/sessions` (which has no top-level
/// `sudo`) both call this on the request as the caller sent it, before the
/// server folds a top-level `sudo` or its host defaults into the sandbox.
///
/// First, a request that names a third-party profile is refused by that name
/// (`ah_config_types::third_party_launch`): this release starts no session
/// under a third-party grant.
pub(crate) fn refuse_posture_with_disabled_sandbox(
    sandbox: Option<&ah_rest_api_contract::SandboxConfig>,
    top_level_sudo: Option<&ah_rest_api_contract::SudoConfig>,
) -> ServerResult<()> {
    ah_config_types::third_party_launch::admit_launch_from_env(
        sandbox.and_then(|sandbox| sandbox.profile.as_deref()),
    )
    .map_err(|refused| ServerError::BadRequest(refused.to_string()))?;
    let Some(sandbox) = sandbox else {
        return Ok(());
    };
    if sandbox.profile.as_deref() != Some(ah_core::agent_executor::DISABLED_SANDBOX_PROFILE) {
        return Ok(());
    }
    // Every `SandboxConfig` field skips serialization when unset, so the keys
    // of its wire form are exactly the keys the caller set, in the caller's
    // own spelling.
    let wire = serde_json::to_value(sandbox).map_err(|error| {
        ServerError::Internal(format!("failed to serialize the sandbox request: {error}"))
    })?;
    let mut conflicting: Vec<String> = wire
        .as_object()
        .map(|fields| {
            fields
                .keys()
                .filter(|key| key.as_str() != "profile")
                .map(|key| format!("sandbox.{key}"))
                .collect()
        })
        .unwrap_or_default();
    if top_level_sudo.is_some() {
        conflicting.push("sudo".to_string());
    }
    if conflicting.is_empty() {
        return Ok(());
    }
    Err(ServerError::BadRequest(format!(
        "sandbox.profile \"disabled\" runs the agents without a sandbox, so no other sandbox \
         posture can apply; remove {} or choose a sandboxed profile",
        conflicting.join(", ")
    )))
}

/// Create a new task and spawn session(s)
///
/// POST /api/v1/tasks
///
/// Creates a task (the user's unit of work) and immediately spawns session(s)
/// based on the task executor configuration:
///
/// - **Native executor** (default): Creates sessions directly with the designated agent(s).
/// - **Agent-harbor executor**: Creates a single session with the start-up agent.
///
/// # Response
///
/// Returns a `CreateTaskResponse` containing:
/// - `session_ids`: Array of session IDs created for this task
/// - `status`: The initial status (queued)
/// - `links`: URLs to access the first session's events and logs
#[utoipa::path(
    post,
    path = "/api/v1/tasks",
    request_body = CreateTaskRequest,
    responses(
        (status = 201, description = "Task created successfully", body = CreateTaskResponse),
        (status = 400, description = "Invalid request"),
        (status = 409, description = "Fleet requirements cannot be satisfied"),
        (status = 423, description = "The vault is locked, so the task's one-off provider key cannot be held for recovery (code `vault-locked`); nothing was created"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn create_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<crate::middleware::tenant::AuthenticatedTenantPrincipal>,
    manager: Option<Extension<crate::manager_consent::ManagerCaller>>,
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body_bytes: axum::body::Bytes,
) -> ServerResult<(StatusCode, Json<CreateTaskResponse>)> {
    let idempotency_key = idempotency_key_header(&headers)?;
    let authority = crate::sudo_authority::LaunchAuthority::of_request(
        &state,
        &team_ctx,
        &principal,
        manager.as_deref(),
        &headers,
    )
    .await?;
    let (status, response) = create_task_from_body(
        state,
        tenant_ctx,
        team_ctx,
        principal,
        &body_bytes,
        crate::admission::TaskLaunchOrigin::manual(idempotency_key).asked_by(authority),
    )
    .await?;
    Ok((status, Json(response)))
}

/// Give a task that names no repository, no working directory and no
/// starting point a scratch workspace (Self-Hosted-Fleet M14,
/// [`ah_core::scratch_workspace`]): `<scratch root>/<task id>`, created now,
/// run in place (there is nothing to isolate it from). A task that names any
/// of them is left as it is. Returns the workspace when it gave one.
fn allocate_scratch_workspace(
    request: &mut CreateTaskRequest,
    task_id: &str,
) -> ServerResult<Option<PathBuf>> {
    let names_workspace =
        request.workspace_path.as_deref().is_some_and(|path| !path.trim().is_empty());
    if names_workspace || request.repo.url.is_some() || request.from_snapshot.is_some() {
        return Ok(None);
    }
    let root = ah_core::scratch_workspace::scratch_workspaces_root();
    let path =
        ah_core::scratch_workspace::create_scratch_workspace(&root, task_id).map_err(|error| {
            ServerError::Internal(format!(
                "could not create a scratch workspace for task {task_id} under {}: {error}",
                root.display()
            ))
        })?;
    tracing::info!(
        task_id,
        workspace = %path.display(),
        "the task names no repository; it runs in a scratch workspace"
    );
    request.workspace_path = Some(path.to_string_lossy().into_owned());
    request.working_copy_mode = Some("in_place".to_string());
    Ok(Some(path))
}

/// Undo what a local native task creation wrote before its sessions were
/// refused because the vault locked after the creation checked it (Agent
/// Session Supervision §3.1 rule 3: a refused creation leaves no task,
/// session, obligation, workspace or process). No session exists: the
/// session store seals every session's credential before it creates any
/// (`DatabaseSessionStore::create_sessions_bound`). Removed here: the task
/// row (its origin and launch envelope are columns of it), its registered
/// context files, and the scratch workspace this creation made, only while
/// it is still empty (`remove_dir`), so nothing anyone wrote is deleted.
/// Kept: the execution contract, the admission record a retry with the same
/// idempotency key finishes the launch under, as it does for any launch that
/// stopped after persisting it; and the task's in-memory placement envelope,
/// which nothing reads for a task that does not exist. A failure is logged;
/// the refusal is answered regardless.
async fn abandon_unstarted_task(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    scratch_workspace: Option<&std::path::Path>,
) {
    if let Err(error) = TaskStore::for_database(state.db.as_ref(), tenant_ctx)
        .delete(&TaskId(task_id.to_string()))
        .await
    {
        tracing::error!(task_id, %error, "could not remove the task row of a refused task creation");
    }
    state.task_context_files.remove(task_id).await;
    if let Some(workspace) = scratch_workspace {
        if let Err(error) = std::fs::remove_dir(workspace) {
            tracing::warn!(
                task_id,
                workspace = %workspace.display(),
                %error,
                "could not remove the scratch workspace of a refused task creation"
            );
        }
    }
}

/// Create `request` on the connected server `server` through the daemon's
/// connection to it (Self-Hosted-Fleet M14, [`crate::fleet_upstream`]).
///
/// The label naming the server is removed first, so the server sees the task
/// exactly as a client of its own would send it; the executor label and
/// `requires` stay, and that server places the task (§3.4). A server with no
/// connections refuses the task instead of running it here while the caller
/// believes it runs there.
async fn create_task_on_connected_server(
    state: &AppState,
    server: &str,
    mut request: CreateTaskRequest,
) -> ServerResult<(StatusCode, CreateTaskResponse)> {
    let Some(upstream) = state.config.fleet_upstream.get() else {
        return Err(ServerError::BadRequest(format!(
            "this task names the connected server '{server}' ({}), but this server holds no \
             connections to other servers; send the task to the local daemon that has \
             '{server}' in its catalog, or to that server directly",
            ah_rest_api_contract::TASK_SERVER_LABEL
        )));
    };
    request.labels.remove(ah_rest_api_contract::TASK_SERVER_LABEL);
    let response = upstream.create_task(server, &request).await?;
    tracing::info!(
        server,
        task_id = %response.task_id,
        sessions = ?response.session_ids,
        "created a task on a connected server"
    );
    Ok((StatusCode::CREATED, response))
}

/// The `Idempotency-Key` header of a launch (`specs/REST-Service/API.md`
/// § "API Conventions"): a retry with the same key and request returns the
/// original task, created under the contract it was admitted with.
fn idempotency_key_header(headers: &axum::http::HeaderMap) -> ServerResult<Option<String>> {
    let Some(value) = headers.get("idempotency-key") else {
        return Ok(None);
    };
    let key = value
        .to_str()
        .map_err(|_| ServerError::BadRequest("Idempotency-Key must be visible ASCII".into()))?
        .trim();
    if key.is_empty() || key.len() > 255 {
        return Err(ServerError::BadRequest(
            "Idempotency-Key must be 1 to 255 characters".into(),
        ));
    }
    Ok(Some(key.to_string()))
}

/// The response for a task that already exists: a launch retried with its
/// idempotency key.
async fn existing_task_response(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<CreateTaskResponse> {
    let sessions = crate::handlers::sdk::task_sessions(state, tenant_ctx, task_id).await?;
    let session_ids: Vec<String> = sessions.iter().map(|session| session.id.clone()).collect();
    let first = session_ids.first().cloned().unwrap_or_default();
    Ok(CreateTaskResponse {
        task_id: task_id.to_string(),
        session_ids,
        status: sessions
            .first()
            .map(|session| session.status.clone())
            .unwrap_or(SessionStatus::Queued),
        links: TaskLinks {
            self_link: format!("/api/v1/sessions/{first}"),
            events: format!("/api/v1/sessions/{first}/events"),
            logs: format!("/api/v1/sessions/{first}/logs"),
        },
        fleet: None,
        phase: None,
        executive_summary: None,
        elapsed_ms: None,
        origins: Vec::new(),
    })
}

/// Create a task from a `CreateTaskRequest` body: the whole of
/// `POST /api/v1/tasks`, shared with the callers that create tasks in
/// process (a schedule occurrence). The launch is admitted first
/// ([`crate::admission::admit_task_request`]); everything after works on the
/// request rebuilt from the admitted contract, and the contract is persisted
/// before the task row exists.
pub(crate) async fn create_task_from_body(
    state: AppState,
    tenant_ctx: TenantContext,
    team_ctx: TeamContext,
    principal: crate::middleware::tenant::AuthenticatedTenantPrincipal,
    body_bytes: &[u8],
    origin: crate::admission::TaskLaunchOrigin,
) -> ServerResult<(StatusCode, CreateTaskResponse)> {
    // Debug: log raw request body before deserialization
    let body_str = String::from_utf8_lossy(body_bytes);
    tracing::debug!(
        raw_body_len = body_str.len(),
        "Raw task creation request body"
    );
    if body_str.contains("acpStdioLaunchCommand") {
        tracing::info!("Request body contains acpStdioLaunchCommand");
    } else {
        tracing::debug!("Request body does NOT contain acpStdioLaunchCommand");
    }
    if request_claims_server_owned_provider_provenance(body_bytes) {
        return Err(ServerError::BadRequest(
            "llmProvider.apiKeyIsPlaceholder is server-managed and cannot be supplied by a task caller"
                .to_string(),
        ));
    }
    if request_uses_retired_extras_key(body_bytes) {
        return Err(ServerError::BadRequest(
            RETIRED_EXTRAS_KEY_REFUSAL.to_string(),
        ));
    }
    if let Some(key) = misspelled_budget_field_in(body_bytes) {
        return Err(ServerError::BadRequest(format!(
            "unknown field '{key}'. The spend ceiling is the typed field \"budget\": {{ \"total\": \
             <number>, \"unit\": \"tokens\" }}. Ignoring a near-miss would create an UNCAPPED task \
             and tell the caller nothing, which is the failure the ceiling exists to prevent"
        )));
    }
    // The spend policy a task is created under must be fully readable. A misspelled
    // `[spend]` or `[org.roles.*.budget]` key anywhere on the layers is refused here,
    // not only at config load, so no task starts under a silently dropped cap.
    crate::budget::refuse_misspelled_spend_policy(&state, &tenant_ctx, &team_ctx).await?;
    let request: CreateTaskRequest = serde_json::from_slice(body_bytes).map_err(|e| {
        tracing::error!(error = %e, body_len = body_bytes.len(), "Failed to deserialize CreateTaskRequest");
        ServerError::BadRequest(format!("Invalid request body: {e}"))
    })?;
    // No session starts under a third-party grant in this release
    // (`ah_config_types::third_party_launch`): decided before the task is
    // forwarded, admitted or its sandbox profile looked up.
    ah_config_types::third_party_launch::admit_launch_from_env(
        request.sandbox.as_ref().and_then(|sandbox| sandbox.profile.as_deref()),
    )
    .map_err(|refused| ServerError::BadRequest(refused.to_string()))?;
    // Before the task may go to another server, which may say nothing about it.
    crate::shield_refusal::refuse_a_request(request.secret_shielding.as_ref())?;
    let overrides = request.execution_profile.as_ref().and_then(|named| named.overrides.as_ref());
    crate::shield_refusal::refuse_a_request(
        overrides.and_then(|overrides| overrides.secret_shielding.as_ref()),
    )?;
    // Self-Hosted-Fleet M14: a task whose labels name a connected server is
    // created THERE, through this daemon's connection, before anything is
    // admitted or prepared here; its placement is that server's decision.
    if let Some(server) = crate::fleet_upstream::requested_server(&request.labels) {
        origin.authority.check_forwarding(&request)?;
        let server = server.to_string();
        return create_task_on_connected_server(&state, &server, request).await;
    }
    reject_tenant_supplied_acp_launch_commands(&request, state.config.deployment_mode)?;
    validate_sub_session_launch(&request, state.config.deployment_mode)?;
    refuse_posture_with_disabled_sandbox(request.sandbox.as_ref(), request.sudo.as_ref())?;

    // ADMISSION (`specs/Execution-Profiles.md` § "Admission"): the request,
    // the execution profile it names and its explicit overrides resolve to one
    // contract, authorized against what holds now (workspace, sandbox
    // profile, untrusted layers, the dependency closure against the
    // repository grant, credential release). Everything below works on the
    // request rebuilt from that contract — the placement and spending checks
    // included — and the contract is persisted before the task row exists. A
    // retry with the same idempotency key runs under the contract it was
    // admitted with, never under defaults changed since.
    // An inline workspace identity is checked first, with its own answers: a
    // malformed one is `400`, one that is not the caller's team's is `404`.
    if let Some(uid) = request.workspace.as_ref().and_then(|w| w.id.as_deref()) {
        crate::handlers::workspaces::workspace_in_caller_scope(&state, &team_ctx, uid).await?;
    }
    let admission_scope = crate::admission::AdmissionScope {
        org_id: tenant_ctx.org_id().as_ref().to_string(),
        team_id: team_ctx.team().map(|team| team.as_str().to_string()),
        principal: principal
            .user_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string),
    };
    let (request, mut prepared_contract, recovered_task_id) =
        match crate::admission::admit_task_request(&state, &admission_scope, &request, &origin)
            .await?
        {
            crate::admission::TaskAdmission::Fresh { request, prepared } => {
                (*request, Some(prepared), None)
            }
            crate::admission::TaskAdmission::Retry { request, contract } => {
                let task_id = contract.stored.task_id.clone().ok_or_else(|| {
                    ServerError::Internal(format!(
                        "execution contract {} names no task",
                        contract.id
                    ))
                })?;
                let exists = TaskStore::for_database(state.db.as_ref(), &tenant_ctx)
                    .get(&TaskId(task_id.clone()))
                    .await
                    .map_err(|error| {
                        ServerError::Internal(format!("read task {task_id}: {error}"))
                    })?
                    .is_some();
                if exists {
                    let response = existing_task_response(&state, &tenant_ctx, &task_id).await?;
                    return Ok((StatusCode::OK, response));
                }
                // The launch stopped after its contract was persisted and
                // before its task existed: finish it, under that contract,
                // unless no session is started under it any more.
                crate::admission::refuse_leaving_repositories_out(Some(contract.as_ref()))?;
                // The contract is asked too: admission looks at nothing for a retry.
                crate::shield_refusal::refuse_a_request(request.secret_shielding.as_ref())?;
                (*request, None, Some(task_id))
            }
        };
    // Nor is one started from a snapshot of a session that is not. Boxed for
    // the size of this future.
    if let Some(snapshot) = request.from_snapshot.as_deref() {
        Box::pin(crate::admission::refuse_snapshot_leaving_repositories_out(
            &state,
            &tenant_ctx,
            snapshot,
        ))
        .await?;
    }
    reject_tenant_supplied_acp_launch_commands(&request, state.config.deployment_mode)?;
    validate_sub_session_launch(&request, state.config.deployment_mode)?;
    refuse_posture_with_disabled_sandbox(request.sandbox.as_ref(), request.sudo.as_ref())?;
    // The workspace the task runs for, by its catalog identity (WA1). It must
    // be a workspace of the caller's team; its sessions then resolve that
    // workspace's DB workspace configuration layer.
    let workspace_uid = match request.workspace.as_ref().and_then(|w| w.id.as_deref()) {
        Some(uid) => Some(
            crate::handlers::workspaces::workspace_in_caller_scope(&state, &team_ctx, uid)
                .await?
                .uid,
        ),
        None => None,
    };
    // The repository the task runs in (Enabled-Practices EP1); its sessions
    // resolve that repository's DB repo layer. Boxed so its state does not
    // enlarge this already very large handler future, which callers (the SDK
    // spawn path) await on ordinary test-thread stacks.
    let repository_id =
        Box::pin(task_repository_id(&state, &tenant_ctx, &team_ctx, &request)).await?;

    // Debug: log agent details for E2E test debugging
    for (i, agent) in request.agents.iter().enumerate() {
        tracing::debug!(
            agent_idx = i,
            software = ?agent.agent.software,
            model = %agent.model,
            has_acp_cmd = agent.acp_stdio_launch_command.is_some(),
            "Task request agent config"
        );
    }

    // Inject default LLM provider if not specified in request
    let mut request = request;
    request.org_id = Some(tenant_ctx.org_id().as_ref().to_string());

    // Apply the operator-provisioned ACP launch command (server-side, multi-
    // tenant-safe). The anti-RCE guard above forbids TENANT-supplied stdio
    // launch commands in multi-tenant mode; the operator instead pins the
    // permitted agent command via server config, and we apply it here to any
    // agent that did not (could not) specify one. Mirrors the
    // `default_llm_provider_url` operator override below.
    if let Some(ref override_cmd) = state.config.execution.acp_stdio_launch_command_override {
        for agent in request.agents.iter_mut() {
            if agent.acp_stdio_launch_command.is_none() {
                agent.acp_stdio_launch_command = Some(override_cmd.clone());
            }
        }
    }
    // Where this task's work runs (Hosted-Tenant-Isolation.md §"Hosted session
    // placement"). A hosted deployment runs it on the organization's own
    // executors and never on this server; a hosted deployment with no executor
    // gateway runs nothing at all, so it refuses here, before any side effect.
    let session_execution = crate::hosted_placement::refuse_unavailable_execution(&state.config)?;
    let requested_engine = request
        .task_executor
        .as_ref()
        .map(|executor| executor.engine)
        .unwrap_or(TaskExecutorEngineConfig::Native);
    if session_execution == crate::hosted_placement::SessionExecution::OrgExecutor
        && requested_engine == TaskExecutorEngineConfig::AgentHarbor
    {
        return Err(ServerError::BadRequest(
            AGENT_HARBOR_ENGINE_NOT_HOSTED.to_string(),
        ));
    }
    // A server for several people starts no task on its own host without its
    // administrator's setting. The executor refuses a native task when it
    // would start it; the orchestrated engines start here, from this handler,
    // so they are refused now, before any side effect.
    if matches!(
        requested_engine,
        TaskExecutorEngineConfig::AgentHarbor | TaskExecutorEngineConfig::ManagerHarness
    ) {
        if let Some(refusal) = crate::hosted_placement::other_peoples_tasks_refusal(&state.config) {
            return Err(ServerError::BadRequest(refusal));
        }
    }
    // Self-Hosted-Fleet M4 (§3.4): a single-user hub places a native task that
    // names an executor or declares `requires` on one of its enrolled
    // executors, through the hosted placement path below rather than a second
    // one. An orchestrated task naming an executor would otherwise run HERE
    // while the caller believes it runs there, so it is refused instead.
    let names_executor = requested_hosted_executor_id(&request.labels).is_some();
    let single_user_placement = crate::hosted_placement::single_user_places_on_enrolled_executor(
        &state.config,
        requested_engine == TaskExecutorEngineConfig::Native,
        names_executor,
        &request.requires,
    );
    if state.config.deployment_mode == DeploymentMode::SingleUser
        && state.config.platform.byo_executor_enabled
        && names_executor
        && requested_engine != TaskExecutorEngineConfig::Native
    {
        return Err(ServerError::BadRequest(
            "This server places only native sessions on an enrolled executor; an orchestrated \
             task (task_executor.engine 'agent-harbor' or 'manager-harness') runs on the server \
             itself and cannot name an executor (agentHarbor.executorId)"
                .to_string(),
        ));
    }
    let hosted_byo_request = (session_execution
        == crate::hosted_placement::SessionExecution::OrgExecutor
        && matches!(
            requested_engine,
            TaskExecutorEngineConfig::Native | TaskExecutorEngineConfig::ManagerHarness
        ))
        || single_user_placement;
    if !hosted_byo_request && request.llm_provider.is_none() {
        if let Some(ref default_url) = state.config.execution.default_llm_provider_url {
            tracing::info!(
                default_llm_provider_url = %default_url,
                "Injecting default LLM provider URL into task request"
            );
            request.llm_provider = Some(LlmProviderConfig {
                // Derived from the agent, not fixed at Anthropic.
                //
                // The style tells the launcher which dialect the agent will
                // speak to this endpoint, and the agents do not agree: Codex,
                // OpenCode and Grok speak OpenAI. Declaring an OpenAI agent as
                // Anthropic does not fail at the declaration — it fails later,
                // as a session that never reaches the endpoint at all, because
                // the launcher configures the wrong provider and the agent
                // falls back to whatever it can find for itself. That is both a
                // broken session and, on a developer's machine, a request to a
                // real provider with the developer's own key.
                api_style: default_api_style_for_request(&request),
                base_url: default_url
                    .parse()
                    .expect("default-llm-provider-url must be a valid URL"),
                // A PLACEHOLDER, not a credential — and named as one, so the
                // launch path can tell. A deployment that declared a default
                // ENDPOINT has not thereby declared a default CREDENTIAL: this
                // literal stands in for the key it did not configure, and
                // `ah_agents::llm_credentials` lists it so it can never
                // displace a credential the operator exported for themselves.
                // See specs/LLM-Request-Capture.md §"Credential
                // precedence for a proxied agent".
                api_key: ah_agents::llm_credentials::REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY
                    .to_string(),
                api_key_is_placeholder: true,
                // The operator's `execution.default_model`, not `None`.
                //
                // For most agents the model is optional and the endpoint
                // decides. For GitHub Copilot it is not: routing it through a
                // custom endpoint puts it in BYOK mode, and BYOK refuses to
                // start at all without an explicit model. A default provider
                // injected with `model: None` therefore produced a session that
                // exited before its first request — with an error about the
                // MODEL, for a provider the caller never named.
                model: state.config.execution.default_model.clone(),
            });
        }
    }

    // Validate prompt is not empty
    if request.prompt.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "Prompt cannot be empty".to_string(),
        ));
    }

    // A sealed credential projection (Self-Hosted-Fleet M7) is taken OFF the
    // label map first: it is ciphertext addressed to the executor, not task
    // metadata, and labels are persisted and echoed on every session.
    let credential_projection =
        take_credential_projection(&mut request.labels).map_err(ServerError::BadRequest)?;
    // The spend ceiling is SET HERE and nowhere else
    // (`Task-Orchestration-SDK.md` §"Spend budget"; M17 built it, M27 moved its
    // entrance). It arrives as the TYPED `budget` field, is validated before any
    // side effect, and is then STAMPED onto `labels` so every session created
    // below carries a copy — which is how `GET /tasks/{id}/budget` reads it back
    // without a second store, and how it survives a daemon restart.
    //
    // The order matters and is the point of M27. An unrecognised
    // `agentHarbor.*` key is refused BEFORE the ceiling is read, so a caller who
    // typo'd the old `agentHarbor.budgetTotal` label gets a `400` rather than an
    // UNCAPPED task. Under M17 that typo produced a task with no ceiling and no
    // warning: admission cannot tell "uncapped" from "the ceiling you asked for
    // was dropped", so every other guard stayed sound and none of them fired.
    crate::budget::refuse_unknown_agent_harbor_labels(&request.labels)
        .map_err(ServerError::BadRequest)?;
    // `ah.launch.*` / `ah.workspace.*` are the server's own record of a
    // sub-session's launch and workspace; a create-task label map that named
    // one would reach every session this task creates, past the envelope
    // validation below and past the multi-tenant refusal of launch decisions.
    crate::sub_session_workspace::refuse_server_owned_launch_labels(&request.labels)
        .map_err(ServerError::BadRequest)?;
    // The channel this task arrived on (`specs/Communication-Channels.md`
    // § "Channel Symmetry"). Validated before any side effect; recorded on the
    // task row right after it exists, and copied onto every feedback request
    // the task raises so the request returns where the user started the work.
    let task_origin = crate::feedback_channels::task_origin_from_request(request.origin.as_ref())?;
    let ceiling =
        crate::budget::BudgetCeiling::from_request(request.budget.as_ref()).map_err(|detail| {
            ServerError::BadRequest(format!("the task's spend ceiling is unusable: {detail}"))
        })?;
    if let Some(ceiling) = ceiling.as_ref() {
        // A usd ceiling is enforced from the price table (EP14), so every
        // agent the task creates sessions for must be on a model it prices —
        // checked here, before any session exists, for the same reason the
        // unreadable ceiling is: a task whose spend cannot be bounded must not
        // start under a ceiling that claims to bound it.
        if ceiling.unit == crate::budget::BudgetUnit::Usd {
            for agent in &request.agents {
                crate::budget::role_estimate(ceiling.unit, "implementation", &agent.model)
                    .map_err(|detail| {
                        ServerError::BadRequest(format!(
                            "the task's spend ceiling is unusable: {detail}"
                        ))
                    })?;
            }
        }
        ceiling.stamp_into(&mut request.labels);
    }

    // Configurable Sudo Broker (M6): fold a top-level `sudo` config into the
    // session's `sandbox.sudo` so a single source of truth flows to the session
    // record and the launch path. The top-level field wins over any embedded
    // `sandbox.sudo`. This makes `request.sudo` behave exactly like the
    // `[sudo]` config section while keeping the field optional (absent = no
    // change). The merge happens before sandbox-default resolution so the
    // resolved sandbox carries the effective sudo config.
    if let Some(top_level_sudo) = request.sudo.clone() {
        let mut sandbox = request.sandbox.take().unwrap_or_default();
        let mut sudo = sandbox.sudo.clone().unwrap_or_default();
        sudo.merge(&top_level_sudo);
        sandbox.sudo = Some(sudo);
        request.sandbox = Some(sandbox);
    }

    // A session placed on an enrolled executor is not given a sandbox
    // restriction its launch does not carry (`hosted_placement`), judged as
    // the request names it.
    if hosted_byo_request {
        crate::hosted_placement::refuse_restrictions_a_placed_launch_drops(
            request.sandbox.as_ref(),
            crate::hosted_placement::PLACED_REQUEST_INSTEAD,
        )
        .map_err(ServerError::BadRequest)?;
    }
    if let Some(sandbox) = request.sandbox.take() {
        let capacity = state.sandbox_host_capacity.host_capacity();
        let sandbox = resolve_sandbox_defaults_for_host(sandbox, capacity);
        sandbox.validate().map_err(|e| {
            tracing::warn!(error = %e, "Sandbox configuration validation failed");
            ServerError::BadRequest(format!("Invalid sandbox configuration: {e}"))
        })?;
        request.sandbox = Some(sandbox);
    }
    validate_allowed_tools(&request, hosted_byo_request)?;
    crate::completion_criteria::admit_completion_criteria(
        request.completion_criteria.as_ref(),
        request
            .sandbox
            .as_ref()
            .map(|sandbox| sandbox.rw_paths.as_slice())
            .unwrap_or_default(),
        state.config.deployment_mode,
        hosted_byo_request,
        request
            .task_executor
            .as_ref()
            .is_none_or(|executor| executor.engine == TaskExecutorEngineConfig::Native),
    )?;
    // A validator runs outside the agent's sandbox; only the server's user
    // may name one (Task-Completion-Criteria.md TCC-AREQ9).
    crate::completion_criteria::admit_validator_caller(
        request.completion_criteria.as_ref(),
        crate::completion_criteria::CriteriaCaller::of_launch(origin.caller.kind),
    )?;
    // The admitted request: its execution profile may name the sandbox profile.
    if let Some(why) = sandbox_profile_problem(request.sandbox.as_ref()) {
        return Err(ServerError::BadRequest(why));
    }
    validate_account_choice(&request, hosted_byo_request)?;
    validate_manager_feed(&request, origin.caller.kind, hosted_byo_request)?;
    // Before the posture is judged, so that one answer names every such setting.
    refuse_sandbox_settings_nobody_keeps(&request)?;
    validate_sandbox_posture(&request)?;
    // Determine the execution mode before any task side effects. Foreground
    // agent executors use `workspace_path` as their working directory; falling
    // back to the server process cwd would expose daemon-local files to tenant
    // supplied commands.
    let executor_engine = request
        .task_executor
        .as_ref()
        .map(|te| te.engine)
        .unwrap_or(TaskExecutorEngineConfig::Native);
    // Native and manager-harness work is placed on the organization's
    // executors in a hosted deployment; the manager harness then runs THERE,
    // as the executor's `manager-harness` agent, not in this process.
    let hosted_byo_native = hosted_byo_request;
    if credential_projection.is_some() && !hosted_byo_native {
        return Err(ServerError::BadRequest(
            "a credential projection is delivered to a session placed on an executor; name \
             one with `executor` / `requires`, or omit the projection"
                .to_string(),
        ));
    }

    if matches!(
        executor_engine,
        TaskExecutorEngineConfig::AgentHarbor | TaskExecutorEngineConfig::ManagerHarness
    ) && request.workspace_path.is_none()
    {
        return Err(ServerError::BadRequest(
            "workspace_path is required when task_executor.engine is 'agent-harbor' or 'manager-harness'".to_string(),
        ));
    }

    // Validate workspace path if provided. A hosted task's workspace is a path
    // on its executor: checked lexically here, and against the roots the
    // executor serves there (`hosted_workspace::validate_executor_workspace_path`).
    if let Some(ref ws_path) = request.workspace_path {
        let checked = if hosted_byo_native {
            crate::hosted_workspace::validate_executor_workspace_path(ws_path)
        } else {
            validate_workspace_path(ws_path, &state.config.execution)
        };
        checked.map_err(|e| {
            tracing::warn!(
                workspace_path = %ws_path,
                error = %e,
                "Workspace path validation failed - rejecting task creation"
            );
            ServerError::BadRequest(e)
        })?;
    }

    // Validate task-associated context files before creating any database
    // records or sessions. These paths are later dereferenced by the context
    // file REST API, so they must be scoped to the task workspace's `.ah/`
    // directory at the request boundary.
    if let Some(ref entries) = request.task_context_files {
        // Registered context files are read and written in the task's
        // workspace `.ah/`. A hosted task's workspace is a path on its
        // organization's executor, which this server never resolves: there the
        // path is checked lexically against the workspace path, and the
        // executor confines it again when it is read or written.
        let hosted = crate::hosted_workspace::served_by_executors(&state);
        // A single-user hub's placed task: its workspace is on the enrolled
        // executor, which this deployment does not serve workspaces from.
        if single_user_placement {
            return Err(ServerError::NotImplemented(
                "taskContextFiles (task context files) are not available for a task placed on \
                 an enrolled executor yet: its workspace is on that executor, and this server \
                 never reads or writes it"
                    .to_string(),
            ));
        }
        let ws_path = request.workspace_path.as_deref().ok_or_else(|| {
            ServerError::BadRequest(
                "workspace_path is required when taskContextFiles are provided".to_string(),
            )
        })?;
        for entry in entries {
            ah_rest_api_contract::ContextFile::validate_name(&entry.name).map_err(|e| {
                tracing::warn!(error = %e, "taskContextFiles entry has invalid name");
                ServerError::BadRequest(e)
            })?;
            if hosted {
                crate::handlers::context_files::hosted_context_relative_path(ws_path, &entry.path)
                    .map(|_| ())
            } else {
                crate::handlers::context_files::validate_registered_context_file_path(
                    ws_path,
                    &entry.path,
                )
            }
            .map_err(|e| {
                tracing::warn!(
                    name = %entry.name,
                    path = %entry.path,
                    error = %e,
                    "taskContextFiles entry has unsafe path"
                );
                ServerError::BadRequest(e)
            })?;
        }
    }

    if let Some(parent_session_id) = request.parent_session_id.as_deref() {
        require_tenant_parent_session(&state, &tenant_ctx, parent_session_id).await?;
    }

    // Hosted placement is decided from durable, tenant-scoped gateway and SVID
    // authority before a task row or session is created. There is deliberately
    // no local/managed-capacity fallback when the BYO gate is enabled.
    let hosted_byo_executor_id = if hosted_byo_native {
        if executor_engine == TaskExecutorEngineConfig::Native
            && (request.agents.is_empty() || request.agents.iter().all(|agent| agent.count == 0))
        {
            return Err(ServerError::BadRequest(
                "At least one agent instance is required for hosted BYO execution".to_string(),
            ));
        }
        if request.llm_provider.is_some() {
            return Err(ServerError::BadRequest(
                "Hosted BYO execution does not accept API credentials in task requests; configure the agent on the executor host"
                    .to_string(),
            ));
        }
        // OT5: hosted BYO placement filters by the active team — org-enrolled OR
        // team-enrolled-for-team OR authorized-for-team executors. An org-level
        // request (no active team) sees every executor enrolled for the org.
        // The task's `requires` is the outer bound of its envelope and binds its
        // own sessions too (API.md §Create Task / Session).
        let active_team_selection = team_ctx.team().map(|t| t.as_str().to_string());
        // A single-user deployment resolves no user id; its executors are
        // anchored to the deployment's one principal, which `owner_principal`
        // names exactly as the self-enroll mint did (Fleet Connect M1 §2.4.5).
        let owner_user = if single_user_placement {
            crate::handlers::executor_enrollment::owner_principal(
                state.config.deployment_mode,
                principal.user_id.as_deref(),
            )
        } else {
            principal.user_id.clone()
        };
        // A native task's sessions whose role the server assembles a prompt
        // for are placed only where the executor delivers it
        // (Enabled-Practices EP2): the task's `requires` plus that capability.
        let mut placement_requires = request.requires.clone();
        if executor_engine == TaskExecutorEngineConfig::Native {
            if let Some(agent) = request.agents.iter().find(|agent| agent.count > 0) {
                placement_requires.extend(crate::hosted_placement::prompt_snapshot_requirements(
                    &request.labels,
                    &agent.agent.software.to_string(),
                ));
            }
        }
        let query = crate::hosted_placement::PlacementQuery {
            team: active_team_selection.as_deref(),
            required_executor: requested_hosted_executor_id(&request.labels),
            preferred_executor: None,
            required_features: &placement_requires,
            owner_user: owner_user.as_deref(),
        };
        let executor_id =
            match crate::hosted_placement::choose_executor(&state, &tenant_ctx, &query).await? {
                Ok(executor_id) => executor_id,
                // The single user owns every executor, so the refusal lists them.
                Err(refusal) if single_user_placement => {
                    return Err(crate::hosted_placement::single_user_refusal(
                        &state,
                        &tenant_ctx,
                        &query,
                        refusal,
                    )
                    .await);
                }
                Err(refusal) => return Err(refusal.into_unavailable()),
            };
        Some(executor_id)
    } else {
        None
    };

    // Perform fleet assignment if fleet configuration is provided
    let fleet_assignment: Option<FleetAssignment> = if let Some(ref fleet_config) = request.fleet {
        // Validate fleet configuration
        fleet_config.validate_config().map_err(|e| {
            tracing::warn!(
                error = %e,
                "Fleet configuration validation failed"
            );
            ServerError::BadRequest(format!("Invalid fleet configuration: {}", e))
        })?;

        let scoped_registry;
        let registry: &dyn HostRegistry =
            if state.config.deployment_mode == DeploymentMode::SingleUser {
                get_host_registry(&state)
            } else {
                let visible_hosts = get_host_registry(&state)
                    .get_available_hosts()
                    .into_iter()
                    .filter(|host| tenant_visible_host(host, &state, &tenant_ctx))
                    .collect();
                scoped_registry = MockHostRegistry::new(visible_hosts);
                &scoped_registry
            };

        // Perform fleet assignment
        let assignment = assign_fleet(fleet_config, registry).map_err(|e| {
            tracing::warn!(
                error = %e,
                fleet_mode = ?fleet_config.mode,
                "Fleet assignment failed"
            );
            match e {
                FleetAssignmentError::RequirementsUnmet(err) => {
                    ServerError::FleetRequirementsUnmet(err)
                }
                FleetAssignmentError::InvalidConfig(msg) => {
                    ServerError::BadRequest(format!("Invalid fleet configuration: {}", msg))
                }
                FleetAssignmentError::NoHostsAvailable => {
                    let mut err = ah_rest_api_contract::FleetRequirementsError::new();
                    err.add_unmet("hosts", "no hosts available in the registry");
                    ServerError::FleetRequirementsUnmet(err)
                }
            }
        })?;

        tracing::info!(
            leader = %assignment.leader.name,
            leader_os = ?assignment.leader.os,
            follower_count = assignment.followers.len(),
            total_hosts = assignment.total_hosts(),
            "Fleet assignment successful"
        );

        Some(assignment)
    } else {
        None
    };

    // Agent Session Supervision §3.1 rule 3: a launch with a one-off provider
    // key is refused, before anything starts, when the vault is locked. It is
    // checked here, after every check of the request and before the first
    // write (the execution contract, the placement envelope, the scratch
    // workspace, the task row), so the refusal (`423 Locked`, `vault-locked`)
    // leaves no task, session, obligation, workspace or process. Only a
    // session this server creates itself holds the key in its vault: a hosted
    // placement refuses a key above, and the orchestrated engines create no
    // session from it. The vault can still lock between this check and the
    // seal; that later refusal is taken back below (`abandon_unstarted_task`).
    if executor_engine == TaskExecutorEngineConfig::Native && hosted_byo_executor_id.is_none() {
        state.session_store.check_one_off_key_can_be_held(&request).await?;
    }

    // Generate a unique task ID (used as a logical grouping for sessions),
    // unless this finishes a launch whose contract already names its task.
    let task_id = recovered_task_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    // PERSIST BEFORE DISPATCH: every check above passed, nothing exists yet.
    // The contract is stored before the task row, so the executor — which
    // may claim a session from the store's cache before the session's row is
    // written — always finds it, and a launch that stops after this line is
    // recovered by its idempotency key under this contract.
    if let Some(mut prepared) = prepared_contract.take() {
        prepared.record_launch_limits(&request);
        let (contract, stored_here) = prepared.persist(&state.db, Some(&task_id), None).await?;
        if !stored_here {
            // A concurrent launch with the same key persisted first.
            let task_id = contract.stored.task_id.clone().unwrap_or_default();
            let response = existing_task_response(&state, &tenant_ctx, &task_id).await?;
            return Ok((StatusCode::OK, response));
        }
    }

    // M19: fix this task's resource envelope HERE, at creation, and nowhere
    // else. `requires` is the capability bound every session of this task is
    // matched against, and `agents[]`'s `tier` fields are the whole of the
    // tier→agent mapping. Everything a Manager may later ask for is selected
    // from what is registered on this line — which is what makes per-node
    // selection safe without prohibiting it.
    //
    // Deliberately NOT stored in the task's `labels`: labels are echoed back on
    // every `TaskSessionInfo`, so a tier map kept there would let the Manager
    // read off which model backs `heavy` — the one thing the indirection
    // exists to withhold.
    state
        .placements
        .register_task(&task_id, request.requires.clone(), &request.agents);

    // Create the task record in the database first (required due to foreign key constraint
    // on sessions.task_id -> tasks.id).
    //
    // Org-Team OT4: stamp the active team onto the new task (and its sessions
    // below) so team-scoped dashboards can filter them. `team = None` leaves the
    // rows org-level (no behavior change for non-team flows).
    let active_team = team_ctx.team().cloned();
    let task_store_db =
        TaskStore::for_database(state.db.as_ref(), &tenant_ctx).with_team(active_team.clone());
    // Self-Hosted-Fleet M14: a native task this server runs itself that names
    // no repository, no working directory and no starting point gets a scratch
    // workspace of its own instead of a placeholder path that does not exist.
    // A placed task is left alone: its executor creates one on its own disk.
    let scratch_workspace = if session_execution == crate::hosted_placement::SessionExecution::Local
        && executor_engine == TaskExecutorEngineConfig::Native
        && hosted_byo_executor_id.is_none()
    {
        allocate_scratch_workspace(&mut request, &task_id)?
    } else {
        None
    };
    let workspace_path = request
        .workspace_path
        .clone()
        .or_else(|| request.repo.url.as_ref().and_then(|url| redact_remote_url(url.as_str())));

    let task_params = CreateTaskParams {
        id: Some(ah_local_db::TaskId(task_id.clone())),
        prompt: request.prompt.clone(),
        workspace_path,
        // WHOSE task this is. Beyond Platform-Analytics PM0's attribution, this
        // is the principal Fleet Connect M1 (§2.4.5) places the task's sessions
        // for: a self-enrolled machine is owner-scoped, and `create_sub_session`
        // reads the requesting principal off this column, because the SDK token
        // a `spawnSession` arrives with names no user.
        //
        // Only a REAL principal is recorded. A single-user deployment resolves
        // none, and it deliberately does not get the synthetic owner id the
        // self-enroll mint anchors that deployment's executors to: this column
        // is also PM0's attribution join key, and manufacturing a user there
        // would put a person in the analytics who does not exist. The placement
        // side supplies that anchor instead — see `owner_principal` — so the two
        // agree about who the single user is without this column having to
        // claim it.
        created_by_user_id: principal
            .user_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string),
    };
    task_store_db.create(&task_params).await.map_err(|e| {
        tracing::error!(error = %e, task_id = %task_id, "Failed to create task record");
        ServerError::Internal(format!("Failed to create task: {}", e))
    })?;
    state.side_effects.record(crate::side_effects::SideEffect::TaskCreation);
    crate::feedback_channels::record_task_origin(&state, &tenant_ctx, &task_id, &task_origin)
        .await?;
    // The launcher flags every sub-session of this task runs with, stored on
    // the task row: the executor renders each sub-session's launch from THIS
    // copy, so a Manager's spawn may select from what the task's creator
    // declared but never widen it, and a daemon restart cannot drop it (which
    // would launch the task's remaining sub-sessions with the launcher
    // defaults — sandbox off — while the task declared it on).
    if let Some(envelope) = request.sub_session_launch.as_ref() {
        let value = serde_json::to_value(envelope).map_err(|error| {
            ServerError::Internal(format!("failed to encode the launch envelope: {error}"))
        })?;
        TaskStore::for_database(state.db.as_ref(), &tenant_ctx)
            .set_sub_session_launch(&TaskId(task_id.clone()), &value)
            .await
            .map_err(|error| {
                ServerError::Internal(format!("failed to record the launch envelope: {error}"))
            })?;
    }

    // Register task-associated context files (the new typed listing,
    // distinct from the prompt-context `contextFiles` field). The
    // listing endpoint merges these with auto-discovered entries under
    // `<workspace>/.ah/`. Entries were validated above before any side
    // effects were created.
    if let Some(ref entries) = request.task_context_files {
        state.task_context_files.register(&task_id, entries.clone()).await;
        tracing::debug!(
            task_id = %task_id,
            count = entries.len(),
            "Registered task-associated context files"
        );
    }

    let db_session_store = ah_local_db::SessionStore::for_database(state.db.as_ref(), &tenant_ctx)
        .with_team(active_team.clone());
    let task_launch_params_store =
        TaskLaunchParamsStore::for_database(state.db.as_ref(), &tenant_ctx);

    // Use the polymorphic SessionStore from state for session creation.
    // This enables agent spawning when using AcpBridgeSessionStore (in E2E tests),
    // while still supporting other session store implementations.
    let mut executor_startup_anchor_session_ids = BTreeSet::new();
    let mut hosted_byo_jobs = Vec::new();
    let session_ids: Vec<String> = match executor_engine {
        TaskExecutorEngineConfig::Native => {
            if let Some(executor_id) = hosted_byo_executor_id.as_deref() {
                let mut session_ids = Vec::new();
                for agent in &request.agents {
                    for _ in 0..agent.count {
                        let session_id = uuid::Uuid::new_v4().to_string();
                        let execute = crate::hosted_placement::execute_agent_request(
                            &session_id,
                            &agent.agent.software.to_string(),
                            &agent.model,
                            &request.prompt,
                            request.workspace_path.clone(),
                            request.working_copy_mode.clone(),
                            Vec::new(),
                        );
                        let execute =
                            with_credential_projection(execute, credential_projection.as_ref());
                        let placed = place_hosted_task_session(
                            &state,
                            &tenant_ctx,
                            &task_id,
                            &request,
                            agent,
                            &session_id,
                            active_team.as_ref(),
                            executor_id,
                            execute,
                            repository_id,
                            workspace_uid.as_deref(),
                        )
                        .await;
                        match placed {
                            Ok(job) => hosted_byo_jobs.push(job),
                            Err(err) => {
                                abandon_hosted_task(
                                    &state,
                                    &tenant_ctx,
                                    &task_id,
                                    &hosted_byo_jobs,
                                )
                                .await;
                                return Err(err);
                            }
                        }
                        session_ids.push(session_id);
                    }
                }
                session_ids
            } else {
                // Native local mode preserves the existing polymorphic spawn path.
                // Bound to the task from their first durable row: the
                // executor may claim a session as soon as it is runnable, and
                // one claimed before its task was known would launch without
                // the task's execution contract (no grant re-check, no
                // prepared workspace).
                let created = state
                    .session_store
                    .create_task_sessions(&request, active_team.as_ref(), &task_id)
                    .await;
                match created {
                    Ok(session_ids) => session_ids,
                    Err(error) => {
                        let locked = error.chain().find_map(|cause| {
                            cause.downcast_ref::<crate::session_credentials::VaultLocked>()
                        });
                        if let Some(locked) = locked {
                            // The vault locked after the check above:
                            // refused as that check refuses, and the task
                            // written since is taken back, so the refusal
                            // still leaves nothing.
                            let refusal = ServerError::from(locked.clone());
                            abandon_unstarted_task(
                                &state,
                                &tenant_ctx,
                                &task_id,
                                scratch_workspace.as_deref(),
                            )
                            .await;
                            return Err(refusal);
                        }
                        tracing::error!(error = %error, task_id = %task_id, "Failed to create sessions");
                        return Err(ServerError::Internal(format!(
                            "Failed to create sessions: {error}"
                        )));
                    }
                }
            }
        }
        TaskExecutorEngineConfig::AgentHarbor => {
            // Agent-harbor executor: Enrich the prompt with semantic search results
            // and agent memory, then spawn the loop driver in a background task.
            // Create a task-bound startup session first so REST/IDE clients get
            // an immediate session event URL, while loop-driver sub-sessions fan
            // out events through that parent via `--parent-session-id`.

            let workspace_path = request.workspace_path.clone().unwrap_or_else(|| ".".to_string());

            // Step 1: Query semantic index for relevant specs
            let mut semantic_results = super::manager_agent::query_semantic_index(
                &workspace_path,
                &request.prompt,
                5,
                state.config.semantic_index_embedding.clone(),
            )
            .await;

            // Step 1b: Merge client-provided context_files with semantic results.
            // Reading the client files is blocking fs I/O; run it on a blocking
            // thread so the async worker is not stalled.
            if let Some(context_files) = request.context_files.clone() {
                let ws = workspace_path.clone();
                let existing = semantic_results.clone();
                let merged = tokio::task::spawn_blocking(move || {
                    merge_context_files(&context_files, &existing, std::path::Path::new(&ws))
                })
                .await
                .map_err(|e| ServerError::Internal(format!("context-file merge task failed: {e}")))?
                .map_err(|e| {
                    tracing::warn!(error = %e, "context_files validation failed");
                    ServerError::BadRequest(e)
                })?;
                semantic_results = merged;
            }

            // Step 2: Load agent memory files
            let memory_files = {
                let ws = workspace_path.to_string();
                tokio::task::spawn_blocking(move || {
                    super::manager_agent::load_memory_files(std::path::Path::new(&ws))
                })
                .await
                .map_err(|e| ServerError::Internal(format!("memory file task failed: {e}")))?
            };

            // Step 3: Build enriched manager agent prompt
            let manager_prompt = super::manager_agent::build_manager_prompt(
                &workspace_path,
                &request.prompt,
                &semantic_results,
                &memory_files,
            );

            tracing::info!(
                semantic_hits = semantic_results.len(),
                memory_files = memory_files.len(),
                prompt_len = manager_prompt.len(),
                "Built enriched manager prompt for AgentHarbor executor"
            );

            let server_port = rest_server_port_for_task_callbacks(&state);

            // NOTE: The enriched manager_prompt will be used when we wire the
            // manager agent as a separate ACP session (before the loop driver).
            // For now, pass the original user prompt to the loop driver, which
            // still runs its own startup phase.
            // TODO: Run manager agent ACP session with manager_prompt, read
            // strategy decision, then launch loop driver with --skip-startup.
            let _ = &manager_prompt; // suppress unused warning

            let loop_agent = loop_driver_agent_for_choices(&request.agents);
            let mut startup_request = request.clone();
            startup_request.working_copy_mode = Some("in_place".to_string());
            let startup_session_ids = create_executor_startup_anchor_session(
                &state,
                &task_id,
                &startup_request,
                "AgentHarbor",
                active_team.as_ref(),
            )
            .await?;
            executor_startup_anchor_session_ids.extend(startup_session_ids.iter().cloned());

            let mut executor_config = ah_core::task_executor::ExecutorConfig::builder()
                .working_dir(PathBuf::from(&workspace_path))
                .task_prompt(request.prompt.clone())
                .agent(loop_agent)
                .task_id(task_id.clone())
                .non_interactive(true);

            if let Some(model) = loop_driver_model_for_choices(&request.agents) {
                executor_config = executor_config.model(model);
            }

            if let Some(task_title) = loop_driver_task_title_from_labels(&request.labels) {
                executor_config = executor_config.task_title(task_title);
            }

            if let Some(port) = server_port {
                executor_config = executor_config.server_port(port);
            }

            if let Some(ref llm) = request.llm_provider {
                executor_config = executor_config.llm_provider(llm.clone());
            }

            executor_config = executor_config.env_vars(executor_launch_sdk_environment(
                &state,
                &task_id,
                &tenant_ctx,
                startup_session_ids.first().map(String::as_str),
            )?);

            // Forward the ACP agent command from the first agent config, if present.
            if let Some(acp_cmd) =
                request.agents.first().and_then(|a| a.acp_stdio_launch_command.as_ref())
            {
                executor_config = executor_config.acp_agent_cmd(acp_cmd.to_command_string());
            }

            if let Some(parent_id) = startup_session_ids.first() {
                executor_config = executor_config.parent_session_id(parent_id.clone());
            }

            // Manager consent boundary: forward the per-task `--auto-answer`
            // categories (CreateTaskRequest.manager.auto_answer) so the loop
            // driver's Manager enforces the boundary the caller requested. Empty
            // / absent leaves the loop driver in its legacy permissive mode.
            if let Some(manager) = request.manager.as_ref() {
                let effective = manager.effective_auto_answer();
                if !effective.is_empty() {
                    executor_config = executor_config.auto_answer(effective);
                }
                if let Some(timing) = manager.auto_answer_timing {
                    executor_config = executor_config.auto_answer_timing(timing);
                }
            }

            let executor_config = executor_config.build().map_err(|e| {
                ServerError::Internal(format!("Failed to build executor config: {e}"))
            })?;

            // Off the async worker: the lookup probes each runtime it finds,
            // and waits up to 20 s for one that hangs.
            let executor = ah_core::task_executor::AgentHarborExecutor::new_async(
                &ah_domain_types::NodejsInterpreter::Auto,
                server_port,
            )
            .await
            .map_err(|e| ServerError::Internal(format!("Failed to create executor: {e}")))?;

            task_store_db
                .update(
                    &TaskId(task_id.clone()),
                    &UpdateTaskParams {
                        status: Some("running".to_string()),
                        workspace_path: None,
                    },
                )
                .await
                .map_err(|e| {
                    tracing::error!(error = %e, task_id = %task_id, "Failed to mark task running");
                    ServerError::Internal(format!("Failed to mark task running: {e}"))
                })?;

            let task_id_for_bg = task_id.clone();
            let state_for_bg = state.clone();
            let tenant_ctx_for_bg = tenant_ctx.clone();
            let startup_session_ids_for_bg = startup_session_ids.clone();
            let workspace_path_for_bg = workspace_path.clone();
            tokio::spawn(async move {
                let (final_task_status, final_session_status) =
                    match executor.execute(executor_config).await {
                        Ok(output) => {
                            tracing::info!(
                                task_id = %task_id_for_bg,
                                exit_code = output.exit_code,
                                "AgentHarbor executor completed"
                            );
                            if output.is_success() {
                                ("completed", SessionStatus::Completed)
                            } else {
                                ("failed", SessionStatus::Failed)
                            }
                        }
                        Err(e) => {
                            tracing::error!(
                                task_id = %task_id_for_bg,
                                error = %e,
                                "AgentHarbor executor failed"
                            );
                            ("failed", SessionStatus::Failed)
                        }
                    };

                append_startup_decision_to_sessions(
                    &state_for_bg,
                    &task_id_for_bg,
                    &workspace_path_for_bg,
                    &startup_session_ids_for_bg,
                    "AgentHarbor",
                )
                .await;

                let task_store =
                    TaskStore::for_database(state_for_bg.db.as_ref(), &tenant_ctx_for_bg);
                if let Err(err) = task_store
                    .update(
                        &TaskId(task_id_for_bg.clone()),
                        &UpdateTaskParams {
                            status: Some(final_task_status.to_string()),
                            workspace_path: None,
                        },
                    )
                    .await
                {
                    tracing::error!(
                        task_id = %task_id_for_bg,
                        status = final_task_status,
                        error = %err,
                        "Failed to update AgentHarbor task final status"
                    );
                }

                mark_startup_sessions_terminal(
                    &state_for_bg,
                    &task_id_for_bg,
                    &startup_session_ids_for_bg,
                    final_session_status,
                    "AgentHarbor",
                )
                .await;
            });

            startup_session_ids
        }
        TaskExecutorEngineConfig::ManagerHarness if hosted_byo_executor_id.is_some() => {
            // Hosted: the manager harness is the executor's `manager-harness`
            // agent, placed on the organization's executor like any native
            // session. It reaches this API through the front door with a
            // task-scoped SDK token, delivered with the command after placement
            // (Platform-Commercial.md: per-session credentials are delivered
            // after placement). This process runs none of it, and reads nothing
            // from the workspace, which is a path on the executor.
            let executor_id = hosted_byo_executor_id.as_deref().unwrap_or_default();
            let session_id = uuid::Uuid::new_v4().to_string();
            let agent = request.agents.first().cloned().unwrap_or_else(|| AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Acp,
                    version: "latest".to_string(),
                },
                model: "default".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            });
            // The task-scoped SDK token itself is not minted here. The placed
            // request is persisted (the assignment keeps it for recovery), and a
            // bearer is never persisted: `hosted_placement` mints the token when
            // it dispatches the command, on whichever replica dispatches it,
            // after a restart too (`hosted_placement::dispatch_request`).
            let credential_env = vec![
                (
                    "AH_SDK_BASE_URL".to_string(),
                    crate::hosted_placement::executor_api_base_url(&state.config),
                ),
                ("AH_TASK_ID".to_string(), task_id.clone()),
                ("AH_PARENT_SESSION_ID".to_string(), session_id.clone()),
            ];
            let execute = crate::hosted_placement::execute_agent_request(
                &session_id,
                ah_executor_control_proto::MANAGER_HARNESS_AGENT,
                &loop_driver_model_for_choices(&request.agents).unwrap_or_default(),
                &request.prompt,
                request.workspace_path.clone(),
                None,
                credential_env
                    .into_iter()
                    .map(
                        |(name, value)| ah_executor_control_proto::AgentCredentialEnv {
                            name,
                            value,
                        },
                    )
                    .collect(),
            );
            let job = place_hosted_task_session(
                &state,
                &tenant_ctx,
                &task_id,
                &request,
                &agent,
                &session_id,
                active_team.as_ref(),
                executor_id,
                execute,
                repository_id,
                workspace_uid.as_deref(),
            )
            .await?;
            hosted_byo_jobs.push(job);
            vec![session_id]
        }
        TaskExecutorEngineConfig::ManagerHarness => {
            // Manager-harness executor: Enrich the prompt with semantic search results
            // and agent memory, then spawn the manager harness in a background task.
            // The manager harness will create its own sessions via the REST API, so
            // we return an empty session_ids list — the client should use the task_id
            // to discover sessions as they are created.

            let workspace_path = request.workspace_path.clone().unwrap_or_else(|| ".".to_string());

            // Step 1: Query semantic index for relevant specs
            let mut semantic_results = super::manager_agent::query_semantic_index(
                &workspace_path,
                &request.prompt,
                5,
                state.config.semantic_index_embedding.clone(),
            )
            .await;

            // Step 1b: Merge client-provided context_files with semantic results.
            // Reading the client files is blocking fs I/O; run it on a blocking
            // thread so the async worker is not stalled.
            if let Some(context_files) = request.context_files.clone() {
                let ws = workspace_path.clone();
                let existing = semantic_results.clone();
                let merged = tokio::task::spawn_blocking(move || {
                    merge_context_files(&context_files, &existing, std::path::Path::new(&ws))
                })
                .await
                .map_err(|e| ServerError::Internal(format!("context-file merge task failed: {e}")))?
                .map_err(|e| {
                    tracing::warn!(error = %e, "context_files validation failed");
                    ServerError::BadRequest(e)
                })?;
                semantic_results = merged;
            }

            // Step 2: Load agent memory files
            let memory_files = {
                let ws = workspace_path.to_string();
                tokio::task::spawn_blocking(move || {
                    super::manager_agent::load_memory_files(std::path::Path::new(&ws))
                })
                .await
                .map_err(|e| ServerError::Internal(format!("memory file task failed: {e}")))?
            };

            // Step 3: Build enriched manager agent prompt
            let manager_prompt = super::manager_agent::build_manager_prompt(
                &workspace_path,
                &request.prompt,
                &semantic_results,
                &memory_files,
            );

            tracing::info!(
                semantic_hits = semantic_results.len(),
                memory_files = memory_files.len(),
                prompt_len = manager_prompt.len(),
                "Built enriched manager prompt for ManagerHarness executor"
            );

            let server_port = rest_server_port_for_task_callbacks(&state);

            let _ = &manager_prompt; // suppress unused warning

            // Create a startup session so SSE subscribers can connect immediately.
            // We create it BEFORE spawning the executor so we can pass the session ID
            // as --parent-session-id for event fan-out.
            let mut startup_request = request.clone();
            startup_request.working_copy_mode = Some("in_place".to_string());
            let startup_session_ids = create_executor_startup_anchor_session(
                &state,
                &task_id,
                &startup_request,
                "ManagerHarness",
                active_team.as_ref(),
            )
            .await?;
            executor_startup_anchor_session_ids.extend(startup_session_ids.iter().cloned());

            let mut executor_config = ah_core::task_executor::ExecutorConfig::builder()
                .working_dir(PathBuf::from(&workspace_path))
                .task_prompt(request.prompt.clone())
                .agent(AgentSoftware::Acp)
                .task_id(task_id.clone())
                .non_interactive(true);

            if let Some(model) = loop_driver_model_for_choices(&request.agents) {
                executor_config = executor_config.model(model);
            }

            if let Some(task_title) = loop_driver_task_title_from_labels(&request.labels) {
                executor_config = executor_config.task_title(task_title);
            }

            if let Some(port) = server_port {
                executor_config = executor_config.server_port(port);
            }

            if let Some(ref llm) = request.llm_provider {
                executor_config = executor_config.llm_provider(llm.clone());
            }

            executor_config = executor_config.env_vars(executor_launch_sdk_environment(
                &state,
                &task_id,
                &tenant_ctx,
                startup_session_ids.first().map(String::as_str),
            )?);

            // Pass the startup session ID so the manager harness includes it as
            // parentSessionId in all sub-session creation requests.
            if let Some(parent_id) = startup_session_ids.first() {
                executor_config = executor_config.parent_session_id(parent_id.clone());
            }

            // Manager consent boundary: forward the per-task `--auto-answer`
            // categories (CreateTaskRequest.manager.auto_answer) so the loop
            // driver's Manager enforces the boundary the caller requested. Empty
            // / absent leaves the loop driver in its legacy permissive mode.
            if let Some(manager) = request.manager.as_ref() {
                let effective = manager.effective_auto_answer();
                if !effective.is_empty() {
                    executor_config = executor_config.auto_answer(effective);
                }
                if let Some(timing) = manager.auto_answer_timing {
                    executor_config = executor_config.auto_answer_timing(timing);
                }
            }

            let executor_config = executor_config.build().map_err(|e| {
                ServerError::Internal(format!("Failed to build executor config: {e}"))
            })?;

            // Off the async worker: the lookup probes each runtime it finds,
            // and waits up to 20 s for one that hangs.
            let executor = ah_core::task_executor::ManagerHarnessExecutor::new_async(
                &ah_domain_types::NodejsInterpreter::Auto,
                server_port,
            )
            .await
            .map_err(|e| ServerError::Internal(format!("Failed to create executor: {e}")))?;

            let task_id_for_bg = task_id.clone();
            let state_for_bg = state.clone();
            let tenant_ctx_for_bg = tenant_ctx.clone();
            let startup_session_ids_for_bg = startup_session_ids.clone();
            let workspace_path_for_bg = workspace_path.clone();
            tokio::spawn(async move {
                let (final_task_status, final_session_status) =
                    match executor.execute(executor_config).await {
                        Ok(output) => {
                            tracing::info!(
                                task_id = %task_id_for_bg,
                                exit_code = output.exit_code,
                                "ManagerHarness executor completed"
                            );
                            if output.is_success() {
                                ("completed", SessionStatus::Completed)
                            } else {
                                ("failed", SessionStatus::Failed)
                            }
                        }
                        Err(e) => {
                            tracing::error!(
                                task_id = %task_id_for_bg,
                                error = %e,
                                "ManagerHarness executor failed"
                            );
                            ("failed", SessionStatus::Failed)
                        }
                    };

                append_startup_decision_to_sessions(
                    &state_for_bg,
                    &task_id_for_bg,
                    &workspace_path_for_bg,
                    &startup_session_ids_for_bg,
                    "ManagerHarness",
                )
                .await;

                let task_store =
                    TaskStore::for_database(state_for_bg.db.as_ref(), &tenant_ctx_for_bg);
                if let Err(err) = task_store
                    .update(
                        &TaskId(task_id_for_bg.clone()),
                        &UpdateTaskParams {
                            status: Some(final_task_status.to_string()),
                            workspace_path: None,
                        },
                    )
                    .await
                {
                    tracing::error!(
                        task_id = %task_id_for_bg,
                        status = final_task_status,
                        error = %err,
                        "Failed to update ManagerHarness task final status"
                    );
                }

                mark_startup_sessions_terminal(
                    &state_for_bg,
                    &task_id_for_bg,
                    &startup_session_ids_for_bg,
                    final_session_status,
                    "ManagerHarness",
                )
                .await;
            });

            startup_session_ids
        }
    };

    // EX13/EX14: the structured `ExtensionsRequest` is stored with each created
    // session (`InternalSession::extensions_request`, set by the session store from
    // the request), and the executor consumes it from there on every launch of
    // the session, a relaunch included. A session placed on an organization's
    // executor consumed its selection when it was placed, where its prompt was
    // assembled and recorded (`hosted_placement::place_session`).

    // Create database records for each session:
    // - SessionRecord: Needed for FK constraint on TaskLaunchParamsRecord
    // - TaskLaunchParamsRecord: Stores the prompt and config for the executor
    //
    // Note: The polymorphic SessionStore may also create its own session records
    // (e.g., AcpBridgeSessionStore uses MockControlSessionStore for in-memory state
    // and agent spawning). The database records are needed for the loop driver.
    // The level every session of this task starts at. Written into the row
    // below, which UPSERTs over the one the session store already inserted, so
    // it must be the same resolution the store made.
    let session_priority = crate::models::creation_priority(state.session_store.as_ref(), &request)
        .await
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    // Likewise the origin each session records (FES-AREQ10); the row's
    // upsert keeps the one the store wrote first in any case.
    let session_origin =
        crate::models::creation_origin_front_end(state.session_store.as_ref(), &request)
            .await
            .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    for (idx, session_id) in session_ids.iter().enumerate() {
        if hosted_byo_jobs.iter().any(|job| job.session_id() == session_id) {
            // Placed: its row, launch parameters and executor assignment were
            // written together by `place_hosted_task_session`. It still runs
            // for the task's catalog workspace (WA1); its job starts only after
            // this loop, so the reference exists before it can run.
            if let Some(uid) = &workspace_uid {
                record_task_workspace_reference(&state, &tenant_ctx, &task_id, session_id, uid)
                    .await?;
            }
            continue;
        }
        let is_executor_startup_anchor = executor_startup_anchor_session_ids.contains(session_id);
        let agent = request.agents.get(idx).or(request.agents.first());

        // Create minimal session record in the database (satisfies FK constraint)
        let session_record = task_session_record(
            session_id,
            &task_id,
            &request,
            agent,
            is_executor_startup_anchor,
            CreationDefaults {
                priority: session_priority,
                origin_front_end: &session_origin,
            },
            repository_id,
        );

        db_session_store.insert(&session_record).await.map_err(|e| {
            tracing::error!(error = %e, session_id = %session_id, "Failed to create session record");
            ServerError::Internal(format!("Failed to create session record: {}", e))
        })?;

        // Before the launch parameters below make the session runnable, so the
        // executor never resolves its configuration without its workspace.
        if let Some(uid) = &workspace_uid {
            record_task_workspace_reference(&state, &tenant_ctx, &task_id, session_id, uid).await?;
        }

        state
            .session_store
            .associate_session_with_task(session_id, &task_id)
            .await
            .map_err(|e| {
                tracing::error!(
                    error = %e,
                    session_id = %session_id,
                    task_id = %task_id,
                    "Failed to associate session with task"
                );
                ServerError::Internal(format!("Failed to associate session with task: {}", e))
            })?;

        if is_executor_startup_anchor {
            tracing::debug!(
                task_id = %task_id,
                session_id = %session_id,
                "Skipping task launch params for non-executable executor startup anchor"
            );
            continue;
        }

        // Create TaskLaunchParamsRecord with the prompt so the executor can run the agent.
        let task_launch_params = task_launch_params(session_id, &request, agent);

        task_launch_params_store
            .insert(&task_launch_params)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, session_id = %session_id, "Failed to create task launch params");
                ServerError::Internal(format!("Failed to create task launch params: {}", e))
            })?;
    }

    if (matches!(executor_engine, TaskExecutorEngineConfig::Native) || hosted_byo_native)
        && !session_ids.is_empty()
    {
        let marked = task_store_db
            .update(
                &TaskId(task_id.clone()),
                &UpdateTaskParams {
                    status: Some("running".to_string()),
                    workspace_path: None,
                },
            )
            .await
            .map_err(|e| {
                tracing::error!(error = %e, task_id = %task_id, "Failed to mark native task running");
                ServerError::Internal(format!("Failed to mark native task running: {e}"))
            });
        if let Err(err) = marked {
            abandon_hosted_task(&state, &tenant_ctx, &task_id, &hosted_byo_jobs).await;
            return Err(err);
        }
    }

    // Register parent-child relationship for event fan-out if parent_session_id is provided
    if let Some(ref parent_id) = request.parent_session_id {
        for session_id in &session_ids {
            let registered = state
                .session_store
                .register_parent_session(session_id, parent_id)
                .await
                .map_err(|e| {
                    tracing::error!(
                        error = %e,
                        session_id = %session_id,
                        parent_id = %parent_id,
                        "Failed to register parent session"
                    );
                    ServerError::Internal(format!("Failed to register parent session: {}", e))
                });
            if let Err(err) = registered {
                abandon_hosted_task(&state, &tenant_ctx, &task_id, &hosted_byo_jobs).await;
                return Err(err);
            }
            // The parent now receives this session's events.
            state.side_effects.record(crate::side_effects::SideEffect::Subscription);
        }
        tracing::info!(
            task_id = %task_id,
            parent_session_id = %parent_id,
            session_count = session_ids.len(),
            "Registered parent-child session relationships for event fan-out"
        );
    }

    // FM23 step 5 (Q3): a Manager session's installer is stored with its
    // durable record before anything launches or dispatches it, so the
    // credential its launch, dispatch or recovery mints names the installer
    // even after a restart. Only the Manager's own launches carry it.
    if origin.caller.kind == LaunchCallerKind::Manager {
        crate::manager_consent::record_manager_session_installers(
            &state,
            &tenant_ctx,
            &session_ids,
        )
        .await;
    }

    // The placed sessions start only now, after their task is `running`: a
    // session that finished first would otherwise reconcile its task to a
    // final status that this handler then overwrote with `running`.
    crate::hosted_placement::spawn_jobs(&state, &tenant_ctx, hosted_byo_jobs);

    let first_session_id = session_ids.first().cloned().unwrap_or_default();

    tracing::info!(
        task_id = %task_id,
        session_count = session_ids.len(),
        executor = ?executor_engine,
        "Created task with sessions"
    );

    // Persist the fleet assignment onto each spawned session so that
    // `GET /api/v1/sessions/{id}/info` can surface leader + followers.
    // Failure to update is logged but does not fail the task creation —
    // the fleet info is still returned in the create response.
    if let Some(ref assignment) = fleet_assignment {
        for sid in &session_ids {
            if let Ok(Some(mut existing)) = state.session_store.get_session(sid).await {
                existing.fleet_assignment = Some(assignment.clone());
                if let Err(err) = state.session_store.update_session(sid, &existing).await {
                    tracing::warn!(
                        session_id = %sid,
                        error = %err,
                        "failed to persist fleet assignment on session"
                    );
                }
            }
        }
    }

    // Configurable Sudo Broker (M6): when the task is created with an armed
    // `[sudo]` config (either top-level `sudo` or `sandbox.sudo`), arm a
    // per-session broker bridge so the agent's privileged invocations are
    // policy-checked and dynamic requests surface via the
    // `GET/POST /api/v1/sessions/{id}/sudo-approvals` endpoints. Registering a
    // `PendingRegistry` per session makes the armed state observable and wires
    // the REST decision endpoint to the broker's M2 `list_pending`/`resolve`
    // seam. When no sudo config is present (the default), nothing is registered
    // and behavior is unchanged.
    if request.sudo_armed() {
        for sid in &session_ids {
            state
                .sudo_approvals
                .register(sid.clone(), ah_sudo_broker::PendingRegistry::new());
        }
        tracing::info!(
            task_id = %task_id,
            session_count = session_ids.len(),
            "Armed per-session sudo broker bridge for task"
        );
    }

    // 201 Created, per the `POST /api/v1/tasks` contract in
    // specs/REST-Service/API.md (and this handler's own utoipa
    // annotation above). Returning a bare `Json` serialized as 200 OK, which
    // contradicted both.
    Ok((
        StatusCode::CREATED,
        CreateTaskResponse {
            task_id: task_id.clone(),
            session_ids,
            status: SessionStatus::Queued,
            links: TaskLinks {
                self_link: format!("/api/v1/sessions/{}", first_session_id),
                events: format!("/api/v1/sessions/{}/events", first_session_id),
                logs: format!("/api/v1/sessions/{}/logs", first_session_id),
            },
            fleet: fleet_assignment,
            phase: None,
            executive_summary: None,
            elapsed_ms: None,
            origins: Vec::new(),
        },
    ))
}

fn reject_tenant_supplied_acp_launch_commands(
    request: &CreateTaskRequest,
    deployment_mode: DeploymentMode,
) -> ServerResult<()> {
    if !matches!(deployment_mode, DeploymentMode::MultiTenant) {
        return Ok(());
    }

    if request.agents.iter().any(|agent| agent.acp_stdio_launch_command.is_some()) {
        tracing::warn!("Rejected tenant-supplied ACP stdio launch command in multi-tenant mode");
        return Err(ServerError::BadRequest(
            "Tenant-supplied ACP stdio launch commands are not allowed in multi-tenant mode"
                .to_string(),
        ));
    }

    Ok(())
}

/// Create a new long-horizon task - STUB
///
/// POST /api/v1/tasks (with loop_type field)
pub async fn create_long_horizon_task(
    State(_state): State<AppState>,
    Json(_request): Json<CreateLongHorizonTaskRequest>,
) -> ServerResult<Json<CreateLongHorizonTaskResponse>> {
    Err(ServerError::NotImplemented(
        "Long-horizon task management is now handled by the loop driver in file-based state."
            .to_string(),
    ))
}

/// List all tasks.
///
/// GET /api/v1/tasks
pub async fn list_tasks(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
    Query(filters): Query<TaskFilterQuery>,
) -> ServerResult<Json<LongHorizonTaskListResponse>> {
    // Org-Team OT4: scope the task list to the active team (org-level rows stay
    // visible). `team = None` preserves org-level behavior.
    let task_store =
        TaskStore::for_database(state.db.as_ref(), &tenant_ctx).with_team(team_ctx.team().cloned());
    validate_task_list_pagination(filters.limit, filters.offset)?;

    // Status and loop type are projected fields: durable session history and
    // loop state can supersede the task row. A request filtering on either
    // projects the complete workspace-scoped candidate set before filtering and
    // pagination so total, page membership, and next_page all describe the same
    // lifecycle view; one that does not projects only its page (below).
    let filter = TaskFilter {
        status: None,
        workspace_path_prefix: filters.workspace_path.clone(),
        limit: None,
        offset: None,
    };
    let mut records = task_store
        .list(&filter)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list tasks: {e}")))?;
    let offset = usize::try_from(filters.offset.unwrap_or(0))
        .map_err(|_| ServerError::BadRequest("offset must be non-negative".to_string()))?;
    let limit =
        filters.limit.map(usize::try_from).transpose().map_err(|_| {
            ServerError::BadRequest("limit must be between 0 and 10000".to_string())
        })?;

    // Without a filter on a projected field (status, loop type), page
    // membership does not depend on the projection, so only the page's rows
    // are projected: the projection reads every candidate session's history
    // (durable events and AHR recordings), and doing that for the whole
    // tenant made `?limit=50` cost the history (5 to 9 s on m1,
    // issues/2026-11-14-get-api-v1-tasks-projects-every-task-before-it-takes-the-page.org).
    // The projection keeps the records' order, so the page is the same one.
    let paged_before_projection = filters.status.is_none() && filters.loop_type.is_none();
    let unfiltered_total = records.len();
    if paged_before_projection {
        records = records.into_iter().skip(offset).take(limit.unwrap_or(usize::MAX)).collect();
    }

    // Build the per-task responses without an N+1 query and without blocking the
    // async runtime. Session ids come from one grouped query instead of a
    // `get_sessions` call per task, and the per-task loop-state file reads (sync
    // fs I/O) run on a blocking thread. Together this keeps `GET /api/v1/tasks`
    // fast while still exposing complete loop-state session topology to the
    // dashboard and editor clients.
    let sessions_by_task = task_store
        .session_records_by_task()
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list task sessions: {e}")))?;
    let mut tasks = task_responses_from_records(
        &state,
        &tenant_ctx,
        team_ctx.team().map(|team| team.as_str()),
        records,
        sessions_by_task,
        // A hosted listing never asks the executors: its projections stay
        // absent (`specs/Hosted-Tenant-Isolation.md` §"The server's own
        // filesystem").
        HashMap::new(),
    )
    .await?;
    if let Some(status) = filters.status.as_deref() {
        tasks.retain(|task| task.status.to_string().eq_ignore_ascii_case(status));
    }
    if let Some(loop_type) = filters.loop_type.as_deref() {
        let requested_loop_type = parse_loop_type(loop_type);
        tasks.retain(|task| requested_loop_type == Some(task.loop_type));
    }
    let total = i64::try_from(if paged_before_projection {
        unfiltered_total
    } else {
        tasks.len()
    })
    .map_err(|_| ServerError::Internal("task count exceeds API range".to_string()))?;
    let tasks = if paged_before_projection {
        tasks
    } else {
        tasks.into_iter().skip(offset).take(limit.unwrap_or(usize::MAX)).collect()
    };

    Ok(Json(LongHorizonTaskListResponse {
        total,
        tasks,
        next_page: task_list_next_page(&filters, total),
    }))
}

fn validate_task_list_pagination(limit: Option<i64>, offset: Option<i64>) -> ServerResult<()> {
    if let Some(limit) = limit {
        if !(0..=10000).contains(&limit) {
            return Err(ServerError::BadRequest(
                "limit must be between 0 and 10000".into(),
            ));
        }
    }
    if let Some(offset) = offset {
        if offset < 0 {
            return Err(ServerError::BadRequest(
                "offset must be non-negative".into(),
            ));
        }
    }
    Ok(())
}

fn task_list_next_page(filters: &TaskFilterQuery, total: i64) -> Option<String> {
    let limit = filters.limit?;
    if limit <= 0 {
        return None;
    }
    let offset = filters.offset.unwrap_or(0);
    let next_offset = offset.saturating_add(limit);
    if next_offset >= total {
        return None;
    }

    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    if let Some(status) = &filters.status {
        serializer.append_pair("status", status);
    }
    if let Some(loop_type) = &filters.loop_type {
        serializer.append_pair("loop_type", loop_type);
    }
    if let Some(workspace_path) = &filters.workspace_path {
        serializer.append_pair("workspace_path", workspace_path);
    }
    serializer.append_pair("limit", &limit.to_string());
    serializer.append_pair("offset", &next_offset.to_string());

    Some(format!("/api/v1/tasks?{}", serializer.finish()))
}

/// Get a specific task by ID.
///
/// GET /api/v1/tasks/{task_id}
///
/// Returns the task record from the database, enriched with loop driver
/// metadata (phase, executive_summary) read from the task's workspace
/// `.ah/loop-state/loop-state.json` file when available.
pub async fn get_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<LongHorizonTaskResponse>> {
    tracing::debug!(task_id = %task_id, "Fetching task details");

    let task_store =
        TaskStore::for_database(state.db.as_ref(), &tenant_ctx).with_team(team_ctx.team().cloned());
    let task_id_typed = ah_local_db::TaskId(task_id.clone());
    let task = task_store
        .get(&task_id_typed)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    Ok(Json(
        task_response_from_record(
            &state,
            &tenant_ctx,
            team_ctx.team().map(|team| team.as_str()),
            &task_store,
            task,
        )
        .await?,
    ))
}

type TaskSseStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

#[derive(Debug, Clone)]
struct TaskScopedSessionEvent {
    task_id: String,
    session_id: String,
    session_order: usize,
    event: SessionEvent,
}

/// Stream merged task events via SSE.
///
/// GET /api/v1/tasks/{task_id}/events
///
/// Replays the current event history for every session belonging to the task,
/// ordered by event timestamp, then follows live session broadcasters for the
/// sessions known at connection time. Each payload includes `task_id` and
/// `session_id` so task-level monitors can attribute identical lifecycle/log
/// events to the session that produced them.
pub async fn stream_task_events(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> ServerResult<Sse<TaskSseStream>> {
    tracing::info!(task_id = %task_id, "SSE: stream_task_events called");

    let sessions = task_sessions_for_task_events(&state, &tenant_ctx, &task_id).await?;
    let session_ids = sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>();

    let mut live_receivers = Vec::with_capacity(session_ids.len());
    for session_id in &session_ids {
        live_receivers.push((
            session_id.clone(),
            state.session_store.subscribe_session_events(session_id).await,
        ));
    }

    let mut history = Vec::new();
    let mut keys = Vec::new();
    for (session_order, session_id) in session_ids.iter().enumerate() {
        let events = load_session_events(&state, session_id, "task_events_stream").await;
        // Each session's events are ordered by its own history's keys (a
        // seconds-era budget event is ordered by its millisecond time), then
        // the sessions are interleaved by them.
        keys.extend(crate::handlers::sessions::chronological_keys(&events));
        for event in events {
            history.push(TaskScopedSessionEvent {
                task_id: task_id.clone(),
                session_id: session_id.clone(),
                session_order,
                event,
            });
        }
    }
    let mut keyed: Vec<(u64, TaskScopedSessionEvent)> = keys.into_iter().zip(history).collect();
    keyed.sort_by_key(|(key, event)| (*key, event.session_order));
    let history: Vec<TaskScopedSessionEvent> = keyed.into_iter().map(|(_, event)| event).collect();

    let after = query.get("after").and_then(|value| value.parse::<usize>().ok()).unwrap_or(0);
    let live_cursor = Arc::new(AtomicUsize::new(history.len()));
    let mut replay_filters = task_history_replay_filters(&history);

    let history_stream = stream::iter(history.into_iter().enumerate().filter_map(
        move |(idx, event)| {
            let cursor = idx + 1;
            (cursor > after).then_some(task_session_event_to_sse(cursor, event))
        },
    ));

    let mut live_streams = Vec::new();
    for (session_id, receiver) in live_receivers {
        let Some(receiver) = receiver else {
            continue;
        };
        let mut replay_filter = replay_filters.remove(&session_id).unwrap_or_default();
        let task_id = task_id.clone();
        let cursor = Arc::clone(&live_cursor);
        let live_stream = BroadcastStream::new(receiver).filter_map(move |result| {
            let next = match result {
                Ok(event) => {
                    if consume_task_history_replay(&mut replay_filter, &event) {
                        None
                    } else {
                        let event_cursor = cursor.fetch_add(1, Ordering::SeqCst) + 1;
                        Some(task_session_event_to_sse(
                            event_cursor,
                            TaskScopedSessionEvent {
                                task_id: task_id.clone(),
                                session_id: session_id.clone(),
                                session_order: usize::MAX,
                                event,
                            },
                        ))
                    }
                }
                Err(_) => None,
            };
            async move { next }
        });
        live_streams.push(Box::pin(live_stream) as TaskSseStream);
    }

    let stream: TaskSseStream = if live_streams.is_empty() {
        Box::pin(history_stream)
    } else {
        Box::pin(history_stream.chain(stream::select_all(live_streams)))
    };

    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")))
}

async fn task_sessions_for_task_events(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<Vec<Session>> {
    let task_store = TaskStore::for_database(state.db.as_ref(), tenant_ctx);
    let task = task_store
        .get(&ah_local_db::TaskId(task_id.to_string()))
        .await
        .map_err(|err| ServerError::Internal(format!("Failed to look up task: {err}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.to_string()))?;

    let filters = FilterQuery {
        status: None,
        agent: None,
        project_id: None,
        org_id: Some(tenant_ctx.org_id().as_ref().to_string()),
        task_id: Some(task_id.to_string()),
        ..FilterQuery::default()
    };
    let mut sessions = state
        .session_store
        .list_sessions_for_tenant(&filters, tenant_ctx.org_id().as_ref(), false)
        .await
        .map_err(|err| ServerError::Internal(format!("Failed to list task sessions: {err}")))?;
    reconcile_task_sessions(state, tenant_ctx, &mut sessions).await?;
    let source = task_loop_state_source(state, tenant_ctx, &task).await;
    let loop_state_ids = loop_state_session_ids_of(&source, &task, &sessions).await?;
    append_loop_state_sessions_to_task_sessions(state, tenant_ctx, loop_state_ids, &mut sessions)
        .await?;

    Ok(sessions)
}

/// Where a single task's loop state is read from: its workspace on this
/// server, or a hosted task's executor.
async fn task_loop_state_source(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task: &ah_local_db::TaskRecord,
) -> LoopStateSource {
    if task_workspace_readable(state) {
        LoopStateSource::Workspace
    } else {
        hosted_loop_state_source(state, tenant_ctx, task).await
    }
}

/// The loop state's own session ids for `task`, whose known sessions are
/// `sessions` (read off the async workers: a local source reads the disk).
async fn loop_state_session_ids_of(
    source: &LoopStateSource,
    task: &ah_local_db::TaskRecord,
    sessions: &[Session],
) -> ServerResult<Vec<String>> {
    let known_session_ids = sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>();
    let (source, workspace_path, task_id) = (
        source.clone(),
        task.workspace_path.clone(),
        task.id.0.clone(),
    );
    tokio::task::spawn_blocking(move || {
        source.session_ids(workspace_path.as_deref(), &task_id, &known_session_ids)
    })
    .await
    .map_err(|error| ServerError::Internal(format!("failed to read the loop state: {error}")))
}

fn task_session_event_to_sse(
    cursor: usize,
    scoped: TaskScopedSessionEvent,
) -> Result<Event, Infallible> {
    let mut payload = public_session_event_json(&scoped.event);
    if let Some(object) = payload.as_object_mut() {
        object.insert("task_id".to_string(), json!(scoped.task_id));
        object.insert("session_id".to_string(), json!(scoped.session_id));
    } else {
        payload = json!({
            "task_id": scoped.task_id,
            "session_id": scoped.session_id,
            "event": payload,
        });
    }

    Ok(Event::default()
        .event("session")
        .id(cursor.to_string())
        .data(payload.to_string()))
}

fn task_history_replay_filters(
    history: &[TaskScopedSessionEvent],
) -> HashMap<String, HashMap<Vec<u8>, usize>> {
    let mut filters: HashMap<String, HashMap<Vec<u8>, usize>> = HashMap::new();
    for scoped in history {
        let key = task_history_replay_key(&scoped.event);
        *filters.entry(scoped.session_id.clone()).or_default().entry(key).or_insert(0) += 1;
    }
    filters
}

fn task_history_replay_key(event: &SessionEvent) -> Vec<u8> {
    serde_json::to_vec(event).unwrap_or_default()
}

fn consume_task_history_replay(
    replay_filter: &mut HashMap<Vec<u8>, usize>,
    event: &SessionEvent,
) -> bool {
    let key = task_history_replay_key(event);
    if let Some(count) = replay_filter.get_mut(&key) {
        if *count > 0 {
            *count -= 1;
            if *count == 0 {
                replay_filter.remove(&key);
            }
            return true;
        }
    }
    false
}

async fn task_response_from_record(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team: Option<&str>,
    task_store: &TaskStore<'_>,
    task: ah_local_db::TaskRecord,
) -> ServerResult<LongHorizonTaskResponse> {
    let task_id = task.id.0.clone();
    let sessions = task_store
        .get_sessions(&task.id)
        .await
        .map_err(|error| ServerError::Internal(format!("failed to list task sessions: {error}")))?;
    // One task: a hosted server reads its loop state from the task's
    // executor, where the listing leaves it absent.
    let sources = if task_workspace_readable(state) {
        HashMap::new()
    } else {
        HashMap::from([(
            task_id.clone(),
            hosted_loop_state_source(state, tenant_ctx, &task).await,
        )])
    };
    task_responses_from_records(
        state,
        tenant_ctx,
        team,
        vec![task],
        HashMap::from([(task_id, sessions)]),
        sources,
    )
    .await?
    .pop()
    .ok_or_else(|| ServerError::Internal("task projection returned no row".to_string()))
}

/// The task responses of `records`. Each task's loop-state projections come
/// from `sources` when it names the task, else from its workspace on this
/// server when this server may read it ([`task_workspace_readable`]), else
/// they are absent.
async fn task_responses_from_records(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team: Option<&str>,
    records: Vec<ah_local_db::TaskRecord>,
    sessions_by_task: HashMap<String, Vec<SessionRecord>>,
    mut sources: HashMap<String, LoopStateSource>,
) -> ServerResult<Vec<LongHorizonTaskResponse>> {
    let session_ids_by_task = sessions_by_task
        .iter()
        .map(|(task_id, sessions)| {
            (
                task_id.clone(),
                sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>(),
            )
        })
        .collect::<HashMap<_, _>>();
    let default_source = if task_workspace_readable(state) {
        LoopStateSource::Workspace
    } else {
        LoopStateSource::Absent
    };
    let mut responses = tokio::task::spawn_blocking(move || {
        records
            .into_iter()
            .map(|task| {
                let ids = session_ids_by_task.get(task.id.0.as_str()).cloned().unwrap_or_default();
                let source =
                    sources.remove(task.id.0.as_str()).unwrap_or_else(|| default_source.clone());
                task_response_from_parts_with(task, ids.len() as i64, ids, &source)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|error| ServerError::Internal(format!("failed to build task projections: {error}")))?;

    let task_ids = responses.iter().map(|response| response.id.clone()).collect::<Vec<_>>();
    let task_bound_session_ids = state
        .session_store
        .session_ids_by_task_for_team(
            &task_ids,
            tenant_ctx.org_id().as_ref(),
            team,
            matches!(state.config.deployment_mode, DeploymentMode::SingleUser),
        )
        .await
        .map_err(|error| {
            ServerError::Internal(format!("failed to validate task session bindings: {error}"))
        })?;
    let mut authorized_ids_by_task = sessions_by_task
        .iter()
        .map(|(task_id, sessions)| {
            (
                task_id.clone(),
                sessions.iter().map(|record| record.id.clone()).collect::<BTreeSet<_>>(),
            )
        })
        .collect::<HashMap<_, _>>();
    for (task_id, session_ids) in task_bound_session_ids {
        authorized_ids_by_task.entry(task_id).or_default().extend(session_ids);
    }
    for response in &mut responses {
        let authorized = authorized_ids_by_task.get(&response.id).cloned().unwrap_or_default();
        retain_authorized_task_session_ids(response, &authorized);
    }

    let candidate_ids = responses
        .iter()
        .flat_map(|response| task_response_loop_state_session_ids(&response.loop_state))
        .collect::<BTreeSet<_>>();
    let live_sessions = state
        .session_store
        .list_sessions_for_team(
            &FilterQuery::default(),
            tenant_ctx.org_id().as_ref(),
            team,
            matches!(state.config.deployment_mode, DeploymentMode::SingleUser),
        )
        .await
        .map_err(|error| ServerError::Internal(format!("failed to batch task sessions: {error}")))?
        .into_iter()
        .filter(|session| candidate_ids.contains(&session.id))
        .map(|session| (session.id.clone(), session))
        .collect::<HashMap<_, _>>();
    let authorized_ids = candidate_ids.into_iter().collect::<Vec<_>>();
    let events_by_session = load_session_events_batch(state, &authorized_ids).await?;

    for response in &mut responses {
        let mut statuses = sessions_by_task
            .get(&response.id)
            .into_iter()
            .flatten()
            .filter_map(|record| {
                session_status_from_record(&record.status).map(|status| (record.id.clone(), status))
            })
            .collect::<BTreeMap<_, _>>();
        let response_ids = task_response_loop_state_session_ids(&response.loop_state);
        let mut updated_candidates = Vec::new();
        for session_id in response_ids {
            if let Some(session) = live_sessions.get(&session_id) {
                statuses.insert(session_id.clone(), session.status.clone());
                updated_candidates.push(session.updated_at);
            }
            if let Some(events) = events_by_session.get(&session_id) {
                if let Some((status, timestamp)) = latest_session_status_event(events) {
                    statuses.insert(session_id, status);
                    if let Ok(timestamp) = i64::try_from(timestamp) {
                        if let Some(at) = chrono::DateTime::from_timestamp_millis(timestamp) {
                            updated_candidates.push(at);
                        }
                    }
                }
            }
        }
        response.updated_at =
            projected_task_updated_at_from_candidates(&response.updated_at, updated_candidates);
        let session_statuses = statuses.values().cloned().collect::<Vec<_>>();
        if !task_status_is_terminal(response.status)
            || session_statuses.iter().any(session_status_keeps_task_active)
        {
            response.status = reconcile_task_status_with_session_statuses(
                response.status,
                &session_statuses,
                response.phase.as_deref(),
            );
        }
        reconcile_task_loop_state_with_session_statuses(response, &statuses);
        response.status =
            reconcile_task_status_with_loop_phase(response.status, response.phase.as_deref());
    }
    Ok(responses)
}

fn retain_authorized_task_session_ids(
    response: &mut LongHorizonTaskResponse,
    authorized: &BTreeSet<String>,
) {
    let mut seen = BTreeSet::new();
    let session_ids = task_response_loop_state_session_ids(&response.loop_state)
        .into_iter()
        .filter(|session_id| authorized.contains(session_id) && seen.insert(session_id.clone()))
        .collect::<Vec<_>>();
    response.session_count = i64::try_from(session_ids.len()).unwrap_or(i64::MAX);

    let Some(object) = response.loop_state.as_object_mut() else {
        return;
    };
    object.insert("sessionIds".to_string(), serde_json::json!(session_ids));
    let active_is_authorized = object
        .get("activeSessionId")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|session_id| authorized.contains(session_id));
    if object.contains_key("activeSessionId") && !active_is_authorized {
        object.insert("activeSessionId".to_string(), serde_json::Value::Null);
    }
}

/// Build a task response from a record and a precomputed session count.
///
/// Reads loop-driver metadata from the workspace via blocking fs I/O, so the
/// task-list endpoint calls this on a blocking thread for the whole page after
/// fetching all session counts in one query (see `list_tasks`).
#[cfg(test)]
fn task_response_from_parts(
    task: ah_local_db::TaskRecord,
    session_count: i64,
    session_ids: Vec<String>,
) -> LongHorizonTaskResponse {
    task_response_from_parts_with(
        task,
        session_count,
        session_ids,
        &LoopStateSource::Workspace,
    )
}

/// How long a hosted single-task route waits for the task's executor to
/// answer a loop-state read (`specs/Hosted-Tenant-Isolation.md` §"The server's
/// own filesystem").
pub(crate) const HOSTED_PROJECTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Where a task response's loop-state projections come from.
#[derive(Debug, Clone)]
pub(crate) enum LoopStateSource {
    /// The task's workspace on this server's disk (a local server), including
    /// the newest loop-driver dump directory as a fallback.
    Workspace,
    /// Files already read (a hosted single task, from its executor): the
    /// standard `.ah/loop-state/loop-state.json` with its modification time,
    /// and `.ah/loop-state/task-config.json`.
    Read {
        loop_state: Option<(String, Option<chrono::DateTime<chrono::Utc>>)>,
        task_config: Option<String>,
    },
    /// No projection (a hosted listing, or an executor that did not answer).
    Absent,
}

impl LoopStateSource {
    /// The loop-state metadata this source holds for `task_id`.
    fn metadata(
        &self,
        workspace_path: Option<&str>,
        task_id: &str,
        ids: &[String],
    ) -> LoopStateMetadata {
        match (self, workspace_path) {
            (LoopStateSource::Workspace, Some(workspace_path)) => {
                read_loop_state_metadata(workspace_path, task_id, ids)
            }
            (
                LoopStateSource::Read {
                    loop_state: Some((content, modified_at)),
                    ..
                },
                _,
            ) => {
                let mut metadata = parse_loop_state_metadata(content);
                metadata.modified_at = *modified_at;
                metadata
            }
            _ => LoopStateMetadata::default(),
        }
    }

    /// The loop driver's own session (`parentSessionId` of its task config).
    fn parent_session_id(
        &self,
        workspace_path: Option<&str>,
        task_id: &str,
        ids: &[String],
    ) -> Option<String> {
        match (self, workspace_path) {
            (LoopStateSource::Workspace, Some(workspace_path)) => {
                read_loop_state_parent_session_id(workspace_path, task_id, ids)
            }
            (
                LoopStateSource::Read {
                    task_config: Some(content),
                    ..
                },
                _,
            ) => parent_session_id_from_task_config(content),
            _ => None,
        }
    }

    /// The loop state's own session ids: the driver's session, then
    /// `sessionIds`.
    fn session_ids(
        &self,
        workspace_path: Option<&str>,
        task_id: &str,
        ids: &[String],
    ) -> Vec<String> {
        let metadata = self.metadata(workspace_path, task_id, ids);
        let parent = self.parent_session_id(workspace_path, task_id, ids);
        loop_state_session_ids_from(&metadata, parent)
    }
}

/// Read `.ah/loop-state/<file_name>` of a hosted `task` from its executor,
/// waiting at most [`HOSTED_PROJECTION_TIMEOUT`]: `None` when it is absent,
/// not UTF-8, or the executor is not connected, does not answer in time or
/// fails the read. A projection never fails the route that shows it.
async fn hosted_loop_state_file(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task: &ah_local_db::TaskRecord,
    file_name: &str,
) -> Option<(String, Option<chrono::DateTime<chrono::Utc>>)> {
    let path = format!(".ah/loop-state/{file_name}");
    let read = async {
        let workspace =
            crate::hosted_workspace::HostedWorkspace::for_task(state, tenant_ctx, task).await?;
        workspace
            .read(
                ah_executor_control_proto::WorkspaceScope::TaskState,
                &path,
                ah_executor_control_proto::workspace::MAX_WORKSPACE_READ_BYTES,
            )
            .await
    };
    match tokio::time::timeout(HOSTED_PROJECTION_TIMEOUT, read).await {
        Ok(Ok(Some(file))) => {
            let modified_at = file
                .entry
                .modified_unix_nanos
                .and_then(|nanos| i64::try_from(nanos).ok())
                .map(chrono::DateTime::<chrono::Utc>::from_timestamp_nanos);
            String::from_utf8(file.bytes).ok().map(|content| (content, modified_at))
        }
        Ok(Ok(None)) => None,
        Ok(Err(error)) => {
            tracing::debug!(task_id = %task.id.0, file = %path, error = %error, "hosted loop-state projection is absent");
            None
        }
        Err(_) => {
            tracing::debug!(task_id = %task.id.0, file = %path, "hosted loop-state projection timed out");
            None
        }
    }
}

/// The loop-state projections of a hosted `task`, from its executor
/// (`loop-state.json` and `task-config.json`, read concurrently).
async fn hosted_loop_state_source(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task: &ah_local_db::TaskRecord,
) -> LoopStateSource {
    let (loop_state, task_config) = tokio::join!(
        hosted_loop_state_file(state, tenant_ctx, task, "loop-state.json"),
        hosted_loop_state_file(state, tenant_ctx, task, "task-config.json"),
    );
    LoopStateSource::Read {
        loop_state,
        task_config: task_config.map(|(content, _)| content),
    }
}

/// Whether this server may read a task's workspace for its loop-state
/// projections. Not in a hosted deployment: there a task's workspace is a
/// tenant-chosen path on its executor, so the projections are absent rather
/// than read from whatever this server holds at that path.
fn task_workspace_readable(state: &AppState) -> bool {
    crate::hosted_placement::local_execution_allowed(&state.config)
}

/// [`task_response_from_parts`], with the loop-state projections from
/// `source`.
fn task_response_from_parts_with(
    task: ah_local_db::TaskRecord,
    session_count: i64,
    session_ids: Vec<String>,
    source: &LoopStateSource,
) -> LongHorizonTaskResponse {
    let task_id = task.id.0.clone();
    let workspace_path = task.workspace_path.clone();
    let loop_metadata = source.metadata(workspace_path.as_deref(), &task_id, &session_ids);
    let loop_state_ids = source.session_ids(workspace_path.as_deref(), &task_id, &session_ids);
    let mut loop_state = loop_metadata.state_json;
    let session_ids = task_response_session_ids(loop_state_ids, session_ids);
    let session_count = session_count.max(session_ids.len() as i64);
    merge_task_session_ids_into_loop_state(&mut loop_state, &session_ids);
    let elapsed_ms = chrono::DateTime::parse_from_rfc3339(&task.created_at).ok().map(|created| {
        let elapsed = chrono::Utc::now().signed_duration_since(created);
        elapsed.num_milliseconds().max(0) as u64
    });
    let status = task_status_from_record(&task.status);
    let status = reconcile_task_status_with_loop_phase(status, loop_metadata.phase.as_deref());

    let updated_at = projected_task_updated_at(&task.updated_at, loop_metadata.modified_at);

    LongHorizonTaskResponse {
        id: task_id.clone(),
        prompt: task.prompt,
        loop_type: loop_metadata.loop_type,
        loop_state,
        iteration: loop_metadata.iteration,
        status,
        workspace_path,
        session_count,
        created_at: task.created_at,
        updated_at,
        links: ah_rest_api_contract::TaskResourceLinks {
            self_link: format!("/api/v1/tasks/{}", task_id),
            sessions: format!("/api/v1/tasks/{}/sessions", task_id),
            events: format!("/api/v1/tasks/{}/events", task_id),
        },
        phase: loop_metadata.phase,
        executive_summary: loop_metadata.executive_summary,
        elapsed_ms,
    }
}

fn projected_task_updated_at(
    task_updated_at: &str,
    loop_state_modified_at: Option<chrono::DateTime<chrono::Utc>>,
) -> String {
    projected_task_updated_at_from_candidates(task_updated_at, loop_state_modified_at)
}

fn projected_task_updated_at_from_candidates<I>(task_updated_at: &str, candidates: I) -> String
where
    I: IntoIterator<Item = chrono::DateTime<chrono::Utc>>,
{
    let Ok(task_updated_at_parsed) = chrono::DateTime::parse_from_rfc3339(task_updated_at) else {
        return task_updated_at.to_string();
    };
    let task_updated_at_utc = task_updated_at_parsed.with_timezone(&chrono::Utc);
    let projected = candidates
        .into_iter()
        .filter(|candidate| *candidate > task_updated_at_utc)
        .max();
    if let Some(projected) = projected {
        projected.to_rfc3339()
    } else {
        task_updated_at.to_string()
    }
}

fn task_response_session_ids(
    loop_state_session_ids: Vec<String>,
    session_ids: Vec<String>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut merged = Vec::new();
    for session_id in session_ids.into_iter().chain(loop_state_session_ids) {
        if seen.insert(session_id.clone()) {
            merged.push(session_id);
        }
    }
    merged
}

fn merge_task_session_ids_into_loop_state(
    loop_state: &mut serde_json::Value,
    session_ids: &[String],
) {
    if session_ids.is_empty() {
        return;
    }
    if !loop_state.is_object() {
        *loop_state = serde_json::Value::Object(serde_json::Map::new());
    }
    let Some(object) = loop_state.as_object_mut() else {
        return;
    };
    let session_ids_value = object
        .entry("sessionIds")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    if !session_ids_value.is_array() {
        *session_ids_value = serde_json::Value::Array(Vec::new());
    }
    let Some(existing) = session_ids_value.as_array_mut() else {
        return;
    };
    let mut seen = existing
        .iter()
        .filter_map(|value| value.as_str().map(ToOwned::to_owned))
        .collect::<BTreeSet<_>>();
    for session_id in session_ids {
        if seen.insert(session_id.clone()) {
            existing.push(serde_json::Value::String(session_id.clone()));
        }
    }
}

fn task_status_from_record(status: &str) -> ah_rest_api_contract::TaskStatus {
    match status {
        "running" => ah_rest_api_contract::TaskStatus::Running,
        "paused" => ah_rest_api_contract::TaskStatus::Paused,
        "completed" => ah_rest_api_contract::TaskStatus::Completed,
        "failed" => ah_rest_api_contract::TaskStatus::Failed,
        "cancelled" => ah_rest_api_contract::TaskStatus::Cancelled,
        _ => ah_rest_api_contract::TaskStatus::Pending,
    }
}

fn session_status_from_record(status: &str) -> Option<SessionStatus> {
    SessionStatus::from_wire_str(status)
}

fn task_response_loop_state_session_ids(loop_state: &serde_json::Value) -> Vec<String> {
    loop_state
        .get("sessionIds")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(ToOwned::to_owned))
        .collect()
}

/// Project a task's status from the statuses of the sessions bound to it.
///
/// `loop_phase` is the task's loop-driver phase when it has one. A phase that
/// is present and not terminal means the driver still owns the task: between
/// two phases every session it has started so far is `completed` and the next
/// one does not exist yet, and a phase session that exits without producing
/// its decision artifact leaves exactly that shape while the driver goes on to
/// the following iteration. Reading "every session is completed" as "the task
/// is completed" inside that window reports a terminal status for a task that
/// is still working — including one whose supervisor is blocked on a pending
/// feedback request — and because a task that is already terminal keeps the
/// status it reached (`specs/REST-Service/API.md`), that momentary answer is
/// what every client ends up remembering. Only the driver's own phase may
/// complete such a task, through [`reconcile_task_status_with_loop_phase`].
///
/// The abnormal projections are deliberately NOT gated on the phase: a running
/// loop whose sessions have all stopped, failed or been cancelled has lost
/// them and is not going to continue, which is what
/// `task_status_projects_failed_when_running_loop_loses_all_sessions` pins.
fn reconcile_task_status_with_session_statuses(
    status: ah_rest_api_contract::TaskStatus,
    session_statuses: &[SessionStatus],
    loop_phase: Option<&str>,
) -> ah_rest_api_contract::TaskStatus {
    if session_statuses.iter().any(session_status_keeps_task_active) {
        ah_rest_api_contract::TaskStatus::Running
    } else if session_statuses
        .iter()
        .any(|session_status| matches!(session_status, SessionStatus::Paused))
    {
        ah_rest_api_contract::TaskStatus::Paused
    } else if matches!(
        status,
        ah_rest_api_contract::TaskStatus::Running | ah_rest_api_contract::TaskStatus::Pending
    ) && !session_statuses.is_empty()
        && session_statuses.iter().all(is_terminal_session_status)
    {
        if session_statuses.iter().any(|session_status| {
            matches!(
                session_status,
                SessionStatus::Failed | SessionStatus::Stopped | SessionStatus::Interrupted
            )
        }) {
            ah_rest_api_contract::TaskStatus::Failed
        } else if session_statuses
            .iter()
            .any(|session_status| matches!(session_status, SessionStatus::Cancelled))
        {
            ah_rest_api_contract::TaskStatus::Cancelled
        } else if loop_phase.is_some() && !loop_phase_is_terminal(loop_phase) {
            status
        } else {
            ah_rest_api_contract::TaskStatus::Completed
        }
    } else {
        status
    }
}

fn reconcile_task_status_with_loop_phase(
    status: ah_rest_api_contract::TaskStatus,
    loop_phase: Option<&str>,
) -> ah_rest_api_contract::TaskStatus {
    match loop_phase {
        Some("completed") => ah_rest_api_contract::TaskStatus::Completed,
        Some("failed" | "stopped") => ah_rest_api_contract::TaskStatus::Failed,
        Some("cancelled") => ah_rest_api_contract::TaskStatus::Cancelled,
        _ => status,
    }
}

fn task_status_is_terminal(status: ah_rest_api_contract::TaskStatus) -> bool {
    matches!(
        status,
        ah_rest_api_contract::TaskStatus::Completed
            | ah_rest_api_contract::TaskStatus::Failed
            | ah_rest_api_contract::TaskStatus::Cancelled
    )
}

/// Whether a **stored** task status is terminal.
///
/// Distinct from [`task_status_is_terminal`], which takes the narrower public
/// [`ah_rest_api_contract::TaskStatus`]: the `tasks.status` column also carries
/// `stopped` and `merged`, which that enum has no variants for and which
/// [`task_status_from_record`] therefore flattens into `pending`. Anything
/// deciding *lifecycle* — above all
/// [`crate::sdk_auth::ensure_task_not_terminal`], which revokes a task-scoped
/// SDK credential the moment its task ends — must read the raw column, or a
/// stopped task's credential would keep working.
///
/// One definition, used by both the revocation check and
/// [`close_task`], so the two can never drift into a state where the CLI
/// believes it closed a task but the credential is still honoured.
pub(crate) fn task_record_status_is_terminal(status: &str) -> bool {
    // `merged` is a TASK status with no session counterpart, so it stays
    // spelled out here; everything else comes from the one session vocabulary.
    status == "merged"
        || ah_notification_routing::lifecycle_of_status(status)
            == ah_notification_routing::SessionLifecycle::Ended
}

fn session_status_keeps_task_active(status: &SessionStatus) -> bool {
    // The inverse of the terminal set, minus `Paused` — a paused session is
    // dormant but not over, and it deliberately does not keep its task
    // "active" for the purposes of this projection.
    //
    // Both new states are terminal, so neither keeps a task active. For
    // `Finished` that is a decision: its workspace is still held, but the
    // thing that must come back for it is the resource reaper, not the task
    // row. What DOES still have to count it is the in-use guard that stops a
    // starting point being tombstoned under a live clone — see
    // `ah_local_db`'s `starting_point_in_use`, which includes `finished` for
    // exactly that reason.
    !status.is_terminal() && !matches!(status, SessionStatus::Paused)
}

fn active_task_session_id(
    session_statuses_by_id: &BTreeMap<String, SessionStatus>,
) -> Option<&str> {
    session_statuses_by_id.iter().find_map(|(session_id, status)| {
        session_status_keeps_task_active(status).then_some(session_id.as_str())
    })
}

fn reconcile_task_loop_state_with_session_statuses(
    response: &mut LongHorizonTaskResponse,
    session_statuses_by_id: &BTreeMap<String, SessionStatus>,
) {
    if task_status_is_terminal(response.status) || loop_phase_is_terminal(response.phase.as_deref())
    {
        clear_active_session(response);
        return;
    }

    let active_session_id = active_task_session_id(session_statuses_by_id);
    let Some(active_session_id) = active_session_id else {
        clear_terminal_active_session(response, session_statuses_by_id);
        return;
    };

    let Some(object) = response.loop_state.as_object_mut() else {
        return;
    };

    let current_active_session = object.get("activeSessionId").and_then(serde_json::Value::as_str);
    let current_is_active = current_active_session.is_some_and(|session_id| {
        session_statuses_by_id
            .get(session_id)
            .is_some_and(session_status_keeps_task_active)
    });
    if !current_is_active {
        object.insert(
            "activeSessionId".to_string(),
            serde_json::Value::String(active_session_id.to_string()),
        );
    }

    if object.contains_key("endedAt") {
        object.insert("endedAt".to_string(), serde_json::Value::Null);
    }
}

fn clear_terminal_active_session(
    response: &mut LongHorizonTaskResponse,
    session_statuses_by_id: &BTreeMap<String, SessionStatus>,
) {
    let Some(object) = response.loop_state.as_object_mut() else {
        return;
    };
    let Some(active_session_id) = object
        .get("activeSessionId")
        .and_then(serde_json::Value::as_str)
        .filter(|session_id| !session_id.trim().is_empty())
    else {
        return;
    };
    let Some(status) = session_statuses_by_id.get(active_session_id) else {
        return;
    };
    if is_terminal_session_status(status) {
        object.insert("activeSessionId".to_string(), serde_json::Value::Null);
    }
}

fn clear_active_session(response: &mut LongHorizonTaskResponse) {
    let Some(object) = response.loop_state.as_object_mut() else {
        return;
    };
    object.insert("activeSessionId".to_string(), serde_json::Value::Null);
}

pub(crate) fn loop_phase_is_terminal(phase: Option<&str>) -> bool {
    matches!(
        phase,
        Some("completed" | "failed" | "cancelled" | "stopped")
    )
}

#[derive(Debug)]
pub(crate) struct LoopStateMetadata {
    loop_type: ah_rest_api_contract::LoopType,
    state_json: serde_json::Value,
    iteration: i32,
    phase: Option<String>,
    executive_summary: Option<String>,
    modified_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Default for LoopStateMetadata {
    fn default() -> Self {
        Self {
            loop_type: ah_rest_api_contract::LoopType::OneOff,
            state_json: serde_json::Value::Null,
            iteration: 0,
            phase: None,
            executive_summary: None,
            modified_at: None,
        }
    }
}
impl LoopStateMetadata {
    /// Whether a loop driver still owns the task this metadata describes.
    ///
    /// The driver records a phase for exactly as long as it is executing the
    /// task and a terminal one once it is done, so a present non-terminal phase
    /// is the authority on "still working". A task with no loop state at all
    /// has no driver and is decided by its sessions as before.
    pub(crate) fn is_live(&self) -> bool {
        self.phase.is_some() && !loop_phase_is_terminal(self.phase.as_deref())
    }
}

/// Read loop driver metadata from the task's workspace.
///
/// Attempts to find and parse `.ah/loop-state/loop-state.json` in the
/// workspace directory. If the loop driver wrote a dump subdirectory, the
/// newest task-matching `loop-state.json` is used.
pub(crate) fn read_loop_state_metadata(
    workspace_path: &str,
    task_id: &str,
    session_ids: &[String],
) -> LoopStateMetadata {
    // Try the standard location first
    let standard = WorkspaceFiles::open(FilePath::new(workspace_path)).and_then(|workspace| {
        read_file_with_modified_at(
            &workspace,
            &FilePath::new(LOOP_STATE_DIRECTORY).join("loop-state.json"),
        )
    });
    let (content, modified_at) = match standard {
        Ok(result) => result,
        Err(_) => {
            if let Some((c, modified_at)) = read_newest_task_dump_file_with_modified_at(
                workspace_path,
                task_id,
                session_ids,
                "loop-state.json",
            ) {
                let mut metadata = parse_loop_state_metadata(&c);
                metadata.modified_at = modified_at;
                return metadata;
            }
            return LoopStateMetadata::default();
        }
    };

    let mut metadata = parse_loop_state_metadata(&content);
    metadata.modified_at = modified_at;
    metadata
}

/// The loop driver's folder, relative to the workspace. Sessions write in it:
/// its files are used only as regular files that no link leads to
/// ([`WorkspaceFiles`]).
const LOOP_STATE_DIRECTORY: &str = ".ah/loop-state";

/// The text of the file `path`, relative to the workspace. One that exists
/// and is not used gets a line in the log.
fn read_loop_state_file(workspace: &WorkspaceFiles, path: &FilePath) -> std::io::Result<String> {
    let limit = ah_executor_control_proto::workspace::MAX_WORKSPACE_READ_BYTES;
    workspace
        .read(path, limit, Links::Refused, |_| true)
        .and_then(|bytes| String::from_utf8(bytes).map_err(std::io::Error::other))
        .inspect_err(|error| {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(file = %path.display(), %error, "a loop state file is not used");
            }
        })
}

/// The text of `file_name` in the loop driver's folder of the workspace at
/// `workspace_path`; `None` when it cannot be read.
fn read_standard_loop_state_file(workspace_path: &str, file_name: &str) -> Option<String> {
    let workspace = WorkspaceFiles::open(FilePath::new(workspace_path)).ok()?;
    read_loop_state_file(
        &workspace,
        &FilePath::new(LOOP_STATE_DIRECTORY).join(file_name),
    )
    .ok()
}

fn read_file_with_modified_at(
    workspace: &WorkspaceFiles,
    path: &FilePath,
) -> Result<(String, Option<chrono::DateTime<chrono::Utc>>), std::io::Error> {
    let content = read_loop_state_file(workspace, path)?;
    let modified_at = workspace.modified(path).ok().map(chrono::DateTime::<chrono::Utc>::from);
    Ok((content, modified_at))
}

fn read_newest_task_dump_file(
    workspace_path: &str,
    task_id: &str,
    session_ids: &[String],
    file_name: &str,
) -> Option<String> {
    read_newest_task_dump_file_with_modified_at(workspace_path, task_id, session_ids, file_name)
        .map(|(content, _)| content)
}

fn read_newest_task_dump_file_with_modified_at(
    workspace_path: &str,
    task_id: &str,
    session_ids: &[String],
    file_name: &str,
) -> Option<(String, Option<chrono::DateTime<chrono::Utc>>)> {
    let workspace = WorkspaceFiles::open(FilePath::new(workspace_path)).ok()?;
    let dump_base = FilePath::new(LOOP_STATE_DIRECTORY);
    let newest = workspace
        .list_folders(dump_base)
        .ok()?
        .into_iter()
        .filter_map(|dump| {
            let dump_dir = dump_base.join(dump);
            if !dump_task_config_matches(&workspace, &dump_dir, task_id, session_ids) {
                return None;
            }
            let candidate = dump_dir.join(file_name);
            Some((workspace.modified(&candidate).ok()?, candidate))
        })
        .max_by_key(|(modified, _)| *modified)?
        .1;

    read_file_with_modified_at(&workspace, &newest).ok()
}

fn dump_task_config_matches(
    workspace: &WorkspaceFiles,
    dump_dir: &FilePath,
    task_id: &str,
    session_ids: &[String],
) -> bool {
    let content = match read_loop_state_file(workspace, &dump_dir.join("task-config.json")) {
        Ok(content) => content,
        Err(_) => return false,
    };
    let parsed: serde_json::Value = match serde_json::from_str(&content) {
        Ok(parsed) => parsed,
        Err(_) => return false,
    };

    if ["taskId", "task_id"]
        .into_iter()
        .filter_map(|key| parsed.get(key).and_then(serde_json::Value::as_str))
        .map(str::trim)
        .any(|candidate| !candidate.is_empty() && candidate == task_id)
    {
        return true;
    }

    let session_ids = session_ids
        .iter()
        .map(|session_id| session_id.trim())
        .filter(|session_id| !session_id.is_empty())
        .collect::<BTreeSet<_>>();
    if session_ids.is_empty() {
        return false;
    }

    ["parentSessionId", "parent_session_id"]
        .into_iter()
        .filter_map(|key| parsed.get(key).and_then(serde_json::Value::as_str))
        .map(str::trim)
        .any(|candidate| session_ids.contains(candidate))
}

/// Parse public task-response metadata from loop-state.json content.
fn parse_loop_state_metadata(content: &str) -> LoopStateMetadata {
    let parsed: serde_json::Value = match serde_json::from_str(content) {
        Ok(v) => v,
        Err(_) => return LoopStateMetadata::default(),
    };

    let phase = parsed.get("phase").and_then(|v| v.as_str()).map(|s| s.to_string());

    let executive_summary = parsed
        .get("executiveSummary")
        .or_else(|| parsed.get("executive_summary"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let loop_type = parsed
        .get("strategy")
        .or_else(|| parsed.get("loopType"))
        .or_else(|| parsed.get("loop_type"))
        .and_then(|v| v.as_str())
        .and_then(parse_loop_type)
        .unwrap_or(ah_rest_api_contract::LoopType::OneOff);

    let iteration = parsed
        .get("iteration")
        .and_then(|v| v.as_i64())
        .and_then(|value| i32::try_from(value).ok())
        .unwrap_or(0);

    LoopStateMetadata {
        loop_type,
        state_json: parsed,
        iteration,
        phase,
        executive_summary,
        modified_at: None,
    }
}

fn parse_loop_type(value: &str) -> Option<ah_rest_api_contract::LoopType> {
    let normalized = value.trim().replace(['-', ' '], "_").to_ascii_uppercase();
    match normalized.as_str() {
        "ONE_OFF" | "ONEOFF" => Some(ah_rest_api_contract::LoopType::OneOff),
        "PLANNING" => Some(ah_rest_api_contract::LoopType::Planning),
        "RESEARCH" => Some(ah_rest_api_contract::LoopType::Research),
        "CUSTOM" | "CUSTOM_LOOP" => Some(ah_rest_api_contract::LoopType::Custom),
        "SPEC_WRITING" | "SPECWRITING" => Some(ah_rest_api_contract::LoopType::SpecWriting),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskLifecycleOperation {
    Pause,
    Resume,
    Stop,
    Cancel,
}

impl TaskLifecycleOperation {
    fn success_status(self) -> TaskControlStatus {
        match self {
            TaskLifecycleOperation::Pause => TaskControlStatus::Paused,
            TaskLifecycleOperation::Resume => TaskControlStatus::Running,
            TaskLifecycleOperation::Stop => TaskControlStatus::Stopped,
            TaskLifecycleOperation::Cancel => TaskControlStatus::Cancelled,
        }
    }

    fn transitional_status(self) -> Option<SessionStatus> {
        match self {
            TaskLifecycleOperation::Pause => Some(SessionStatus::Pausing),
            TaskLifecycleOperation::Resume => Some(SessionStatus::Resuming),
            TaskLifecycleOperation::Stop | TaskLifecycleOperation::Cancel => {
                Some(SessionStatus::Stopping)
            }
        }
    }

    fn final_status(self) -> SessionStatus {
        match self {
            TaskLifecycleOperation::Pause => SessionStatus::Paused,
            TaskLifecycleOperation::Resume => SessionStatus::Running,
            TaskLifecycleOperation::Stop => SessionStatus::Stopped,
            TaskLifecycleOperation::Cancel => SessionStatus::Cancelled,
        }
    }

    fn is_actionable(self, status: &SessionStatus) -> bool {
        match self {
            TaskLifecycleOperation::Pause => matches!(
                status,
                SessionStatus::Queued
                    | SessionStatus::Provisioning
                    | SessionStatus::Running
                    | SessionStatus::Resuming
            ),
            TaskLifecycleOperation::Resume => {
                matches!(status, SessionStatus::Paused | SessionStatus::Pausing)
            }
            TaskLifecycleOperation::Stop => matches!(
                status,
                SessionStatus::Queued
                    | SessionStatus::Provisioning
                    | SessionStatus::Running
                    | SessionStatus::Pausing
                    | SessionStatus::Paused
                    | SessionStatus::Resuming
            ),
            TaskLifecycleOperation::Cancel => matches!(
                status,
                SessionStatus::Queued
                    | SessionStatus::Provisioning
                    | SessionStatus::Running
                    | SessionStatus::Pausing
                    | SessionStatus::Paused
                    | SessionStatus::Resuming
                    | SessionStatus::Stopping
            ),
        }
    }

    fn skip_reason(self, status: &SessionStatus) -> &'static str {
        if is_terminal_session_status(status) {
            return "session already in terminal state";
        }

        match (self, status) {
            (TaskLifecycleOperation::Pause, SessionStatus::Paused | SessionStatus::Pausing) => {
                "session already paused"
            }
            (TaskLifecycleOperation::Resume, SessionStatus::Running | SessionStatus::Resuming) => {
                "session already running"
            }
            (TaskLifecycleOperation::Stop, SessionStatus::Stopping) => "session already stopping",
            (TaskLifecycleOperation::Cancel, SessionStatus::Cancelled) => {
                "session already cancelled"
            }
            (TaskLifecycleOperation::Pause, _) => "session status is not pauseable",
            (TaskLifecycleOperation::Resume, _) => "session status is not resumable",
            (TaskLifecycleOperation::Stop, _) => "session status is not stoppable",
            (TaskLifecycleOperation::Cancel, _) => "session status is not cancellable",
        }
    }
}

fn is_terminal_session_status(status: &SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Cancelled
            | SessionStatus::Stopped
            | SessionStatus::Interrupted
    )
}

async fn mark_startup_sessions_terminal(
    state: &AppState,
    task_id: &str,
    session_ids: &[String],
    status: SessionStatus,
    executor_label: &str,
) {
    for session_id in session_ids {
        match update_lifecycle_session_status(state, session_id, status.clone()).await {
            Ok(_) => {
                tracing::debug!(
                    task_id = %task_id,
                    session_id = %session_id,
                    status = %status,
                    executor = executor_label,
                    "Marked executor startup session terminal"
                );
            }
            Err(err) => {
                tracing::error!(
                    task_id = %task_id,
                    session_id = %session_id,
                    status = %status,
                    executor = executor_label,
                    error = %err,
                    "Failed to mark executor startup session terminal"
                );
            }
        }
    }
}

async fn append_startup_decision_to_sessions(
    state: &AppState,
    task_id: &str,
    workspace_path: &str,
    session_ids: &[String],
    executor_label: &str,
) {
    let Some(message) = read_startup_decision_log_message(workspace_path, task_id, session_ids)
    else {
        tracing::debug!(
            task_id = %task_id,
            executor = executor_label,
            workspace_path = %workspace_path,
            "No loop-driver startup decision found for startup session history projection"
        );
        return;
    };

    for session_id in session_ids {
        let timestamp_ms = chrono::Utc::now().timestamp_millis() as u64;
        let event = SessionEvent::log(SessionLogLevel::Info, message.clone(), None, timestamp_ms);
        if let Err(err) = state.session_store.add_session_event(session_id, event).await {
            tracing::error!(
                task_id = %task_id,
                session_id = %session_id,
                executor = executor_label,
                error = %err,
                "Failed to append startup decision to startup session history"
            );
        }
    }
}

fn read_startup_decision_log_message(
    workspace_path: &str,
    task_id: &str,
    session_ids: &[String],
) -> Option<String> {
    let standard = read_standard_loop_state_file(workspace_path, "startup-decision.json");
    let content = standard.or_else(|| {
        read_newest_task_dump_file(
            workspace_path,
            task_id,
            session_ids,
            "startup-decision.json",
        )
    })?;
    startup_decision_log_message(&content)
}

fn startup_decision_log_message(content: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(content).ok()?;
    let strategy = parsed
        .get("strategy")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("unknown");
    let pipeline = startup_decision_pipeline_label(strategy);
    let reasoning = parsed
        .get("reasoning")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty());

    Some(match reasoning {
        Some(reasoning) => {
            format!("Manager selected the {pipeline} ({strategy}). {reasoning}")
        }
        None => format!("Manager selected the {pipeline} ({strategy})."),
    })
}

fn startup_decision_pipeline_label(strategy: &str) -> &'static str {
    match strategy.trim().replace(['-', ' '], "_").to_ascii_uppercase().as_str() {
        "PLANNING" => "implementation-review pipeline",
        "CUSTOM" => "curated-backlog loop",
        "ONE_OFF" | "ONEOFF" => "one-off execution path",
        "RESEARCH" => "research pipeline",
        "SPEC_WRITING" | "SPECWRITING" => "spec-writing pipeline",
        _ => "startup execution path",
    }
}

async fn update_lifecycle_session_status(
    state: &AppState,
    session_id: &str,
    status: SessionStatus,
) -> anyhow::Result<SessionStatus> {
    let Some(mut session) = state.session_store.get_session(session_id).await? else {
        anyhow::bail!("session disappeared during lifecycle fan-out");
    };

    session.session.status = status.clone();
    if is_terminal_session_status(&status) {
        session.session.ended_at = Some(chrono::Utc::now());
    }
    state.session_store.update_session(session_id, &session).await?;
    Ok(status)
}

pub(crate) async fn update_background_session_status(
    state: &AppState,
    session_id: &str,
    status: SessionStatus,
) -> anyhow::Result<SessionStatus> {
    let Some(mut session) = state.background_session_store.get_session(session_id).await? else {
        anyhow::bail!("session disappeared during background lifecycle fan-out");
    };

    session.session.status = status.clone();
    if is_terminal_session_status(&status) {
        session.session.ended_at = Some(chrono::Utc::now());
    }
    state.background_session_store.update_session(session_id, &session).await?;
    Ok(status)
}

async fn current_session_status(state: &AppState, session_id: &str) -> Option<SessionStatus> {
    state
        .session_store
        .get_session(session_id)
        .await
        .ok()
        .flatten()
        .map(|session| session.session.status)
}

async fn call_lifecycle_controller(
    state: &AppState,
    operation: TaskLifecycleOperation,
    session_id: &str,
) -> anyhow::Result<()> {
    let Some(controller) = state.task_controller.as_ref() else {
        return Ok(());
    };

    match operation {
        TaskLifecycleOperation::Pause => controller.pause_task(session_id).await,
        TaskLifecycleOperation::Resume => controller.resume_task(session_id).await,
        TaskLifecycleOperation::Stop => controller.stop_task(session_id).await,
        TaskLifecycleOperation::Cancel => controller.cancel_task(session_id).await,
    }
}

/// The mechanism recorded with the pause of a supervised session the daemon
/// launched or adopted (Agent Session Supervision §4, "Pausing and resuming
/// a daemon-launched session": the answer names the mechanism the recorded
/// paused state names). `None` for any other session, and when it cannot be
/// read (the pause itself succeeded; a failed read is logged).
async fn recorded_pause_mechanism(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> Option<String> {
    let obligations =
        ah_local_db::SessionObligationStore::for_database(state.db.as_ref(), tenant_ctx);
    match obligations.pause_mechanism(session_id).await {
        Ok(mechanism) => mechanism,
        Err(error) => {
            tracing::warn!(%session_id, %error, "the pause mechanism of a paused session could not be read");
            None
        }
    }
}

async fn task_lifecycle_fanout(
    tenant_ctx: TenantContext,
    state: AppState,
    task_id: String,
    operation: TaskLifecycleOperation,
) -> ServerResult<(StatusCode, Json<TaskControlResponse>)> {
    let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
    let task = task_store
        .get(&ah_local_db::TaskId(task_id.clone()))
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?;
    if task.is_none() {
        return Err(ServerError::TaskNotFound(task_id));
    }

    let filters = ah_rest_api_contract::FilterQuery {
        status: None,
        agent: None,
        project_id: None,
        org_id: None,
        task_id: Some(task_id.clone()),
        ..Default::default()
    };
    let sessions = state
        .session_store
        .list_sessions_for_tenant(&filters, tenant_ctx.org_id().as_ref(), false)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list task sessions: {e}")))?;

    let mut affected_sessions = Vec::new();
    let mut skipped_sessions = Vec::new();
    let mut failed_sessions = Vec::new();
    // How many of the failures are refusals that changed nothing.
    let mut refused_sessions = 0_usize;

    for session in sessions {
        let session_id = session.id.clone();
        if !operation.is_actionable(&session.status) {
            skipped_sessions.push(TaskControlSkippedSession {
                id: session_id,
                status: session.status.clone(),
                reason: operation.skip_reason(&session.status).to_string(),
            });
            continue;
        }

        if let Some(transitional) = operation.transitional_status() {
            if let Err(err) =
                update_lifecycle_session_status(&state, &session_id, transitional).await
            {
                failed_sessions.push(TaskControlFailedSession {
                    id: session_id.clone(),
                    status: current_session_status(&state, &session_id).await,
                    error: err.to_string(),
                });
                continue;
            }
        }

        if let Err(err) = call_lifecycle_controller(&state, operation, &session_id).await {
            // A refused pause or resume of a daemon-launched session (no
            // mechanism could pause or resume its tree, Agent Session
            // Supervision §4 "Pausing and resuming a daemon-launched
            // session") leaves the session's state as it was: the
            // transitional status written above is put back.
            if err.downcast_ref::<crate::executor::SessionControlRefused>().is_some() {
                refused_sessions += 1;
                if operation.transitional_status().is_some() {
                    if let Err(restore) =
                        update_lifecycle_session_status(&state, &session_id, session.status.clone())
                            .await
                    {
                        tracing::warn!(
                            %session_id,
                            %restore,
                            "the state of a session whose control was refused could not be restored"
                        );
                    }
                }
            }
            failed_sessions.push(TaskControlFailedSession {
                id: session_id.clone(),
                status: current_session_status(&state, &session_id).await,
                error: err.to_string(),
            });
            continue;
        }

        match update_lifecycle_session_status(&state, &session_id, operation.final_status()).await {
            Ok(status) => affected_sessions.push(TaskControlAffectedSession {
                id: session_id.clone(),
                status,
                pause_mechanism: if matches!(operation, TaskLifecycleOperation::Pause) {
                    recorded_pause_mechanism(&state, &tenant_ctx, &session_id).await
                } else {
                    None
                },
            }),
            Err(err) => failed_sessions.push(TaskControlFailedSession {
                id: session_id.clone(),
                status: current_session_status(&state, &session_id).await,
                error: err.to_string(),
            }),
        }
    }

    let status = if failed_sessions.is_empty() {
        if affected_sessions.is_empty() {
            TaskControlStatus::Unchanged
        } else {
            operation.success_status()
        }
    } else {
        TaskControlStatus::Partial
    };

    let http_status = if failed_sessions.is_empty() {
        StatusCode::OK
    } else if affected_sessions.is_empty() && refused_sessions == failed_sessions.len() {
        // Every session refused the control and none changed: the request
        // conflicts with what the sessions are, it is not a runtime failure.
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_GATEWAY
    };

    Ok((
        http_status,
        Json(TaskControlResponse {
            id: task_id,
            status,
            affected_sessions,
            skipped_sessions,
            failed_sessions,
            message: None,
        }),
    ))
}

pub(crate) async fn pause_task_lifecycle(
    tenant_ctx: TenantContext,
    state: AppState,
    task_id: String,
) -> ServerResult<(StatusCode, TaskControlResponse)> {
    let (status, Json(response)) =
        task_lifecycle_fanout(tenant_ctx, state, task_id, TaskLifecycleOperation::Pause).await?;
    Ok((status, response))
}

/// Pause a task.
///
/// POST /api/v1/tasks/{task_id}/pause
pub async fn pause_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(_request): Json<PauseTaskRequest>,
) -> ServerResult<(StatusCode, Json<TaskControlResponse>)> {
    let (status, response) = pause_task_lifecycle(tenant_ctx, state, task_id).await?;
    Ok((status, Json(response)))
}

/// Resume a task.
///
/// POST /api/v1/tasks/{task_id}/resume
pub async fn resume_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(_request): Json<ResumeTaskRequest>,
) -> ServerResult<(StatusCode, Json<TaskControlResponse>)> {
    task_lifecycle_fanout(tenant_ctx, state, task_id, TaskLifecycleOperation::Resume).await
}

/// Stop a task gracefully.
///
/// POST /api/v1/tasks/{task_id}/stop
pub async fn stop_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<(StatusCode, Json<TaskControlResponse>)> {
    task_lifecycle_fanout(tenant_ctx, state, task_id, TaskLifecycleOperation::Stop).await
}

/// Cancel a task immediately.
///
/// DELETE /api/v1/tasks/{task_id}
pub async fn cancel_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<(StatusCode, Json<TaskControlResponse>)> {
    task_lifecycle_fanout(tenant_ctx, state, task_id, TaskLifecycleOperation::Cancel).await
}

/// The body of `DELETE /api/v1/tasks/{task_id}` for an in-process caller:
/// the scheduled-task runner cancels a run's downstream task through it
/// (`crate::scheduled_launch::AdmittingFireDispatcher`), so a `Replace`
/// overlap or a `timeout_secs` expiry reaches the task the same way a
/// client's cancel does, without a loopback request.
pub(crate) async fn cancel_task_in_process(
    state: AppState,
    tenant_ctx: TenantContext,
    task_id: String,
) -> ServerResult<TaskControlResponse> {
    task_lifecycle_fanout(tenant_ctx, state, task_id, TaskLifecycleOperation::Cancel)
        .await
        .map(|(_, Json(response))| response)
}

/// Body of `POST /api/v1/tasks/{id}/close`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseTaskRequest {
    /// The terminal status the task reached. Only `completed`, `failed` and
    /// `cancelled` are accepted; anything else is a 400 rather than a silent
    /// no-op, because the caller's whole reason for calling is to end the task.
    pub status: ah_rest_api_contract::TaskStatus,
}

/// Result of `POST /api/v1/tasks/{id}/close`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseTaskResponse {
    pub id: String,
    /// The status the task now holds — the requested one, or the terminal
    /// status it had already reached.
    pub status: ah_rest_api_contract::TaskStatus,
    /// Whether this call is what ended the task. `false` on a repeat call.
    pub changed: bool,
}

/// Close a task that the caller itself ran to completion.
///
/// POST /api/v1/tasks/{task_id}/close
///
/// **Why this is not `stop`/`cancel`.** Those two fan out over the task's
/// *sessions* — they ask a running agent to wind down — and deliberately never
/// write `tasks.status`; a task with no sessions is `unchanged` by both. That is
/// exactly the shape of a task opened by `ah exec` for a workflow run: it names
/// no agent, so it has no session to stop, and neither route could ever end it.
///
/// Ending it matters for two reasons, one of them a credential lifetime.
/// `specs/Task-Orchestration-SDK.md` promises that a task-scoped SDK
/// token "expires when the task reaches a terminal status", and
/// [`crate::sdk_auth::ensure_task_not_terminal`] is the code that keeps that
/// promise — it is the *only* early revocation there is, since the JWT's own
/// `exp` is thirty days out. A run that never ends its task therefore leaves a
/// live manager-scoped credential behind for a month. Second, a non-terminal
/// task row lists and renders as live work forever.
///
/// **Authorization.** Normal REST auth. Deliberately absent from the SDK
/// allowlist in [`crate::sdk_auth::authorize_task_sdk_tail`]: the caller here is
/// the process that *owns* the run, and a task credential that could terminate
/// its own task would let a prompt-injected loop end the work it was supposed to
/// do. It is tenant-scoped like every other task route, so closing another
/// tenant's task is a 404.
///
/// Idempotent: a task that is already terminal keeps the status it reached and
/// reports `changed: false`, so a retry after a dropped response cannot rewrite
/// a `failed` run as `completed`.
pub async fn close_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(request): Json<CloseTaskRequest>,
) -> ServerResult<(StatusCode, Json<CloseTaskResponse>)> {
    use ah_rest_api_contract::TaskStatus;

    let terminal = match request.status {
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
        other => {
            return Err(ServerError::BadRequest(format!(
                "close requires a terminal status (completed, failed or cancelled), got '{other}'"
            )));
        }
    };

    let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
    let task = task_store
        .get(&TaskId(task_id.clone()))
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    if task_record_status_is_terminal(&task.status) {
        return Ok((
            StatusCode::OK,
            Json(CloseTaskResponse {
                id: task_id,
                status: task_status_from_record(&task.status),
                changed: false,
            }),
        ));
    }

    task_store
        .update(
            &TaskId(task_id.clone()),
            &UpdateTaskParams {
                status: Some(terminal.to_string()),
                workspace_path: None,
            },
        )
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to close task: {e}")))?;

    tracing::info!(task_id = %task_id, status = terminal, "closed task");

    Ok((
        StatusCode::OK,
        Json(CloseTaskResponse {
            id: task_id,
            status: request.status,
            changed: true,
        }),
    ))
}

/// `GET /api/v1/tasks/{id}/placements` — where this task's work actually ran.
///
/// **Operator-facing, and deliberately NOT in the SDK allowlist.** The SDK's
/// own session views report neither the executor nor the model behind a tier
/// (`crate::placement::redact_tier_backed_agent`), because a Manager that could
/// read them back could enumerate the fleet and the agent set by spawning one
/// session per tier. This route reports both, to a caller holding REAL REST
/// authentication — the user who provisioned the fleet, or a test asserting
/// that the node requiring `os.windows` landed on the Windows executor.
///
/// The asymmetry is the point, and it is enforced by `sdk_auth.rs`'s
/// default-deny tail rather than by this handler: an SDK token reaching
/// `/tasks/:id/placements` is refused before the handler runs.
pub async fn get_task_placements(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<serde_json::Value>> {
    // The tenant check is the same one every other task route makes: a
    // placement record names a host, and a host is not cross-tenant knowledge.
    let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
    let task = task_store
        .get(&ah_local_db::TaskId(task_id.clone()))
        .await
        .map_err(|err| ServerError::Internal(format!("Failed to look up task: {err}")))?;
    if task.is_none() {
        return Err(ServerError::TaskNotFound(task_id));
    }
    let placements = state.placements.records_for_task(&task_id);
    Ok(Json(serde_json::json!({
        "taskId": task_id,
        "placements": placements,
    })))
}

/// Get sessions for a task - STUB
///
/// GET /api/v1/tasks/{task_id}/sessions
pub async fn get_task_sessions(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<TaskSessionsResponse>> {
    use ah_rest_api_contract::{FilterQuery, TaskSessionInfo};

    let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
    let task = task_store
        .get(&ah_local_db::TaskId(task_id.clone()))
        .await
        .map_err(|err| ServerError::Internal(format!("Failed to look up task: {err}")))?;
    let Some(task) = task else {
        let session = state
            .session_store
            .get_session_for_tenant(&task_id, tenant_ctx.org_id().as_ref(), false)
            .await
            .map_err(|err| {
                ServerError::Internal(format!("Failed to look up standalone session: {err}"))
            })?;
        if session.is_some()
            || legacy_session_material_exists(&state, &tenant_ctx, &task_id).await?
        {
            return Ok(Json(TaskSessionsResponse {
                task_id,
                sessions: Vec::new(),
                total: 0,
            }));
        }
        return Err(ServerError::TaskNotFound(task_id));
    };

    // List sessions filtered by task_id
    let filters = FilterQuery {
        status: None,
        agent: None,
        project_id: None,
        org_id: Some(tenant_ctx.org_id().as_ref().to_string()),
        task_id: Some(task_id.clone()),
        ..FilterQuery::default()
    };

    let mut sessions = state
        .session_store
        .list_sessions_for_tenant(&filters, tenant_ctx.org_id().as_ref(), false)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list sessions: {}", e)))?;
    reconcile_task_sessions(&state, &tenant_ctx, &mut sessions).await?;
    // The loop state's own sessions: from the workspace on this server, or a
    // hosted task's from its executor (absent when it does not answer).
    let source = task_loop_state_source(&state, &tenant_ctx, &task).await;
    let loop_state_ids = loop_state_session_ids_of(&source, &task, &sessions).await?;
    append_loop_state_sessions_to_task_sessions(&state, &tenant_ctx, loop_state_ids, &mut sessions)
        .await?;
    let workspace_path = task.workspace_path.clone();

    let startup_session_id = {
        let known_session_ids =
            sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>();
        let task_id = task_id.clone();
        tokio::task::spawn_blocking(move || {
            source.parent_session_id(workspace_path.as_deref(), &task_id, &known_session_ids)
        })
        .await
        .map_err(|error| ServerError::Internal(format!("failed to read the loop state: {error}")))?
    };
    let total = sessions.len() as i64;

    let session_infos: Vec<TaskSessionInfo> = sessions
        .into_iter()
        .map(|s| {
            let role =
                task_session_response_role(&s.task.labels, &s.id, startup_session_id.as_deref());
            let iteration = s
                .task
                .labels
                .get("iteration")
                .or_else(|| s.task.labels.get("sdk.iteration"))
                .and_then(|value| value.parse::<i32>().ok());
            TaskSessionInfo {
                id: s.id.clone(),
                task_id: Some(task_id.clone()),
                // M19: a session whose agent came from a TIER does not report
                // which agent that was. Withholding it only on the spawn
                // response would be no protection at all — the Manager reads
                // this list on every wake-up, so a leak here is the same leak
                // one request later.
                agent: crate::placement::redact_tier_backed_agent(
                    &s.task.labels,
                    Some(s.agent.agent.software.to_string()),
                ),
                role,
                iteration,
                status: s.status.to_string(),
                started_at: s.started_at.map(|dt| dt.to_rfc3339()).unwrap_or_default(),
                ended_at: s.ended_at.map(|dt| dt.to_rfc3339()),
                parent_session_ids: s.parent_session_ids,
                continues_from: s.continues_from,
                forked_from: s.forked_from,
                agentharborfs_branch_id: s.agentharborfs_branch_id,
                base_snapshot: s.base_snapshot,
                starting_point_selection: s.starting_point_selection,
                starting_point_fallback_reason: s.starting_point_fallback_reason,
                head_snapshot: s.head_snapshot,
                prompt: Some(s.task.prompt),
                result: task_session_result(&s.task.labels, &s.status),
                labels: s.task.labels,
            }
        })
        .collect();

    Ok(Json(TaskSessionsResponse {
        task_id,
        sessions: session_infos,
        total,
    }))
}

/// A session's VALIDATED result, or `None`.
///
/// `None` covers three cases that a Manager must not have to distinguish by
/// guessing: the session submitted nothing, its submissions never satisfied its
/// `outputSchema`, or it did not succeed. The last is why `status` is read here
/// rather than trusting the stored value alone — a session that recorded a
/// conforming result and then crashed did not succeed, and its half-finished
/// answer must not be readable as the session's output.
///
/// The value is server-written (`handlers::sdk::submit_result`) and was
/// validated before it was stored, so nothing unvalidated can surface here.
fn task_session_result(
    labels: &HashMap<String, String>,
    status: &ah_rest_api_contract::SessionStatus,
) -> Option<serde_json::Value> {
    if matches!(
        status,
        ah_rest_api_contract::SessionStatus::Failed
            | ah_rest_api_contract::SessionStatus::Cancelled
    ) {
        return None;
    }
    labels
        .get(crate::output_schema::RESULT_LABEL)
        .and_then(|raw| serde_json::from_str(raw).ok())
}

fn task_session_response_role(
    labels: &HashMap<String, String>,
    session_id: &str,
    startup_session_id: Option<&str>,
) -> Option<String> {
    labels
        .get("sdk.role")
        .or_else(|| labels.get("role"))
        .map(|role| role.trim())
        .filter(|role| !role.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            startup_session_id
                .filter(|startup_session_id| *startup_session_id == session_id)
                .map(|_| "startup".to_string())
        })
}

async fn append_loop_state_sessions_to_task_sessions(
    state: &AppState,
    tenant_ctx: &TenantContext,
    loop_state_session_ids: Vec<String>,
    sessions: &mut Vec<Session>,
) -> ServerResult<()> {
    let mut seen = sessions.iter().map(|session| session.id.clone()).collect::<BTreeSet<_>>();
    for session_id in loop_state_session_ids {
        if !seen.insert(session_id.clone()) {
            continue;
        }
        match require_tenant_session(state, tenant_ctx, &session_id).await {
            Ok(session) => {
                let mut session = session.session;
                reconcile_task_session_status_from_events(state, &mut session).await;
                sessions.push(session);
            }
            Err(ServerError::SessionNotFound(_)) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

async fn reconcile_task_sessions(
    state: &AppState,
    tenant_ctx: &TenantContext,
    sessions: &mut Vec<Session>,
) -> ServerResult<()> {
    let mut reconciled = Vec::with_capacity(sessions.len());
    for mut session in sessions.drain(..) {
        match require_tenant_session(state, tenant_ctx, &session.id).await {
            Ok(internal) => {
                session = internal.session;
                reconcile_task_session_status_from_events(state, &mut session).await;
                reconciled.push(session);
            }
            Err(ServerError::SessionNotFound(_)) => {
                reconcile_task_session_status_from_events(state, &mut session).await;
                reconciled.push(session);
            }
            Err(err) => return Err(err),
        }
    }
    *sessions = reconciled;
    Ok(())
}

async fn reconcile_task_session_status_from_events(state: &AppState, session: &mut Session) {
    let Ok(events) = state.session_store.get_session_events(&session.id).await else {
        return;
    };
    let Some((status, timestamp_ms)) = latest_session_status_event(&events) else {
        return;
    };
    session.status = status;
    if is_terminal_session_status(&session.status) {
        session.ended_at = chrono::DateTime::from_timestamp_millis(timestamp_ms as i64)
            .or(session.ended_at)
            .or(session.started_at);
    } else {
        session.ended_at = None;
    }
}

/// The status a session's own event log last reported.
///
/// Shared with the task-graph scheduler (M16): a session record's `status`
/// column is not reconciled by `push_event`, so a scheduler reading only the
/// row would see `queued` for a session that had already finished — and would
/// then never advance the node bound to it.
pub(crate) fn latest_session_status(events: &[SessionEvent]) -> Option<SessionStatus> {
    latest_session_status_event(events).map(|(status, _)| status)
}

fn latest_session_status_event(events: &[SessionEvent]) -> Option<(SessionStatus, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Status(status) => Some((status.status.clone(), event.timestamp())),
            _ => None,
        })
        .max_by_key(|(_, timestamp)| *timestamp)
}

#[cfg(test)]
fn loop_state_session_ids(
    workspace_path: &str,
    task_id: &str,
    known_session_ids: &[String],
) -> Vec<String> {
    LoopStateSource::Workspace.session_ids(Some(workspace_path), task_id, known_session_ids)
}

/// The loop state's own session ids: `parent` (the driver's session), then
/// `sessionIds`, each once.
fn loop_state_session_ids_from(
    metadata: &LoopStateMetadata,
    parent: Option<String>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut session_ids = Vec::new();

    if let Some(parent_session_id) = parent {
        if seen.insert(parent_session_id.clone()) {
            session_ids.push(parent_session_id);
        }
    }

    metadata
        .state_json
        .get("sessionIds")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .map(str::trim)
        .filter(|session_id| !session_id.is_empty())
        .for_each(|session_id| {
            if seen.insert(session_id.to_owned()) {
                session_ids.push(session_id.to_owned());
            }
        });

    session_ids
}

fn read_loop_state_parent_session_id(
    workspace_path: &str,
    task_id: &str,
    session_ids: &[String],
) -> Option<String> {
    let standard = read_standard_loop_state_file(workspace_path, "task-config.json");
    let content = standard.or_else(|| {
        read_newest_task_dump_file(workspace_path, task_id, session_ids, "task-config.json")
    })?;
    parent_session_id_from_task_config(&content)
}

/// The loop driver's session named by a `task-config.json`.
fn parent_session_id_from_task_config(content: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(content).ok()?;
    ["parentSessionId", "parent_session_id"]
        .into_iter()
        .filter_map(|key| parsed.get(key).and_then(|value| value.as_str()))
        .map(str::trim)
        .find(|session_id| !session_id.is_empty())
        .map(ToOwned::to_owned)
}

// =============================================================================
// Task Diff Endpoint
// =============================================================================

/// Get the accumulated diff for a task.
///
/// `GET /api/v1/tasks/{id}/diff`
///
/// For AgentHarborFS-backed tasks, this aggregates the snapshot-backed branch diffs
/// from every task session so multi-session tasks surface files across branches.
/// Tasks without AgentHarborFS branches fall back to the legacy live-workspace git diff.
pub async fn get_task_diff(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<(HeaderMap, Json<TaskDiffResponse>)> {
    tracing::debug!(task_id = %task_id, "Fetching task diff");

    // 1. Look up the task to get its workspace_path
    let task_store = ah_local_db::TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
    let task_id_typed = ah_local_db::TaskId(task_id.clone());
    let task = task_store
        .get(&task_id_typed)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;
    // The legacy diff runs git (including `git add -N`) in the task's workspace.
    // A hosted task's workspace is on its executor, which runs the same diff
    // there (`workspace_task_diff`); the hosted server never runs git itself.
    if crate::hosted_workspace::served_by_executors(&state) {
        let workspace =
            crate::hosted_workspace::HostedWorkspace::for_task(&state, &tenant_ctx, &task).await?;
        let diff: TaskDiffResponse = workspace
            .inspect(ah_executor_control_proto::WorkspaceInspection::TaskDiff {
                task_id: task_id.clone(),
            })
            .await?;
        return Ok((task_diff_deprecation_headers(), Json(diff)));
    }

    let workspace_path = task.workspace_path.ok_or_else(|| {
        ServerError::BadRequest(format!("Task {task_id} has no workspace path configured"))
    })?;

    let workspace_dir = FilePath::new(&workspace_path);
    if !workspace_dir.is_dir() {
        return Err(ServerError::BadRequest(format!(
            "Workspace path '{}' does not exist or is not a directory",
            workspace_path
        )));
    }

    let diff = if let Some(diff) =
        agentharborfs_task_branch_diff(&state, &tenant_ctx, &task_id, &workspace_path).await?
    {
        diff
    } else {
        legacy_workspace_task_diff(&task_id, &workspace_path).await?
    };

    Ok((task_diff_deprecation_headers(), Json(diff)))
}

/// The deprecation headers of `GET /api/v1/tasks/{id}/diff`.
fn task_diff_deprecation_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("Deprecation", HeaderValue::from_static("true"));
    headers.insert(
        "Sunset",
        HeaderValue::from_static("Thu, 31 Dec 2026 23:59:59 GMT"),
    );
    headers.insert(
        "Warning",
        HeaderValue::from_static(
            "299 - \"GET /api/v1/tasks/{id}/diff is deprecated; use snapshot, branch, or session diff endpoints\"",
        ),
    );
    headers
}

/// The live-workspace `git diff` of a task whose workspace is at
/// `workspace_path` on this machine: the legacy arm of [`get_task_diff`].
///
/// A hosted executor runs it on the task's workspace on its own disk
/// ([`ah_executor_control_proto::WorkspaceInspection::TaskDiff`]), so the
/// hosted server never runs git in a tenant-chosen path of its own.
pub async fn workspace_task_diff(
    task_id: &str,
    workspace_path: &str,
) -> ServerResult<TaskDiffResponse> {
    workspace_task_diff_with(
        &crate::git_invocation::GitInvocation::plain(),
        task_id,
        workspace_path,
    )
    .await
}

/// [`workspace_task_diff`] with `git` invoked as `git_invocation` says: the
/// hardened invocation a hosted executor uses in a tenant's repository
/// (`specs/Executor-Enrollment.md` §6.9 "Git").
pub async fn workspace_task_diff_with(
    git_invocation: &crate::git_invocation::GitInvocation,
    task_id: &str,
    workspace_path: &str,
) -> ServerResult<TaskDiffResponse> {
    if !FilePath::new(workspace_path).is_dir() {
        return Err(ServerError::BadRequest(format!(
            "Workspace path '{}' does not exist or is not a directory",
            workspace_path
        )));
    }
    legacy_workspace_task_diff_with(git_invocation, task_id, workspace_path).await
}

async fn legacy_workspace_task_diff(
    task_id: &str,
    workspace_path: &str,
) -> ServerResult<TaskDiffResponse> {
    legacy_workspace_task_diff_with(
        &crate::git_invocation::GitInvocation::plain(),
        task_id,
        workspace_path,
    )
    .await
}

async fn legacy_workspace_task_diff_with(
    git: &crate::git_invocation::GitInvocation,
    task_id: &str,
    workspace_path: &str,
) -> ServerResult<TaskDiffResponse> {
    let cwd = FilePath::new(workspace_path);
    // A hardened invocation stages the intent-to-add entries below into a
    // private copy of the index, so the inspection never writes the
    // repository's own; a plain one uses the repository's index, as a local
    // server always has.
    let (git, _private_index) = git.private_index(cwd).map_err(|e| {
        ServerError::Internal(format!("Failed to prepare a private git index: {e}"))
    })?;
    let git = &git;
    // The agent-harbor control directory `.ah/` (loop-state, memory, stash,
    // process-observations, …) is internal bookkeeping the executor writes into
    // the live workspace. It is never user-authored content, so it must not
    // surface in the user-facing task diff / modified-files list (the same
    // reason `.ah` is skipped by the milestone workspace scan). We exclude it
    // from every git invocation below via a pathspec so the diff, stat, numstat,
    // and untracked-file list all agree and stay stable as the executor drains
    // its own observations after the agent's edits land.
    const EXCLUDE_AH: &str = ":(exclude).ah/**";

    // Get untracked files.
    let untracked_output = git
        .tokio_command(
            cwd,
            &git.diff_args(&[
                "ls-files",
                "--others",
                "--exclude-standard",
                "--",
                ".",
                EXCLUDE_AH,
            ]),
        )
        .output()
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to run git ls-files: {e}")))?;

    let untracked_files: Vec<String> = String::from_utf8_lossy(&untracked_output.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect();

    // Stage all files (including untracked) so we can diff them. We use
    // `git add -N` (intent-to-add) so untracked files appear in diff without
    // actually staging their content.
    if !untracked_files.is_empty() {
        let _ = git.tokio_command(cwd, &git.diff_args(&["add", "-N", "."])).output().await;
    }

    // Run `git diff HEAD` for the full unified diff.
    let diff_output = git
        .tokio_command(
            cwd,
            &git.diff_args(&["diff", "HEAD", "--", ".", EXCLUDE_AH]),
        )
        .output()
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to run git diff: {e}")))?;

    let diff = String::from_utf8_lossy(&diff_output.stdout).to_string();

    // Run `git diff --stat HEAD` for the summary.
    let stat_output = git
        .tokio_command(
            cwd,
            &git.diff_args(&["diff", "--stat", "HEAD", "--", ".", EXCLUDE_AH]),
        )
        .output()
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to run git diff --stat: {e}")))?;

    let stat = String::from_utf8_lossy(&stat_output.stdout).to_string();

    // Run `git diff --numstat HEAD` to get precise line counts.
    let numstat_output = git
        .tokio_command(
            cwd,
            &git.diff_args(&["diff", "--numstat", "HEAD", "--", ".", EXCLUDE_AH]),
        )
        .output()
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to run git diff --numstat: {e}")))?;

    let numstat = String::from_utf8_lossy(&numstat_output.stdout);
    let mut files_changed: usize = 0;
    let mut lines_added: usize = 0;
    let mut lines_removed: usize = 0;

    for line in numstat.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3 {
            files_changed += 1;
            // Binary files show "-" instead of numbers
            lines_added += parts[0].parse::<usize>().unwrap_or(0);
            lines_removed += parts[1].parse::<usize>().unwrap_or(0);
        }
    }

    tracing::debug!(
        task_id = %task_id,
        files_changed,
        lines_added,
        lines_removed,
        untracked = untracked_files.len(),
        "Task diff computed"
    );

    Ok(TaskDiffResponse {
        task_id: task_id.to_string(),
        workspace_path: workspace_path.to_string(),
        diff,
        stat,
        files_changed,
        lines_added,
        lines_removed,
        untracked_files,
    })
}

async fn agentharborfs_task_branch_diff(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    workspace_path: &str,
) -> ServerResult<Option<TaskDiffResponse>> {
    let filters = FilterQuery {
        status: None,
        agent: None,
        project_id: None,
        org_id: Some(tenant_ctx.org_id().as_ref().to_string()),
        task_id: Some(task_id.to_string()),
        ..FilterQuery::default()
    };

    let sessions = state
        .session_store
        .list_sessions_for_tenant(&filters, tenant_ctx.org_id().as_ref(), false)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list sessions: {e}")))?;

    let mut branch_ids: BTreeSet<String> = sessions
        .iter()
        .filter_map(|session| session.agentharborfs_branch_id.clone())
        .collect();

    for session in &sessions {
        let branches = state.agentharborfs_snapshots.list_branches_for_tenant(
            &ListAgentHarborFsBranchesQuery {
                workspace_path: None,
                session_id: Some(session.id.clone()),
            },
            tenant_ctx.org_id().as_ref(),
            false,
        )?;
        branch_ids.extend(branches.branches.into_iter().map(|branch| branch.id));
    }

    if branch_ids.is_empty() {
        return Ok(None);
    }

    let mut diff_chunks = Vec::new();
    let mut stat_chunks = Vec::new();
    let mut files_by_path: BTreeMap<String, SnapshotDiffFileStat> = BTreeMap::new();

    for branch_id in branch_ids {
        if let Err(err) = require_agentharborfs_branch_access(state, tenant_ctx, &branch_id) {
            tracing::debug!(
                task_id = %task_id,
                branch_id = %branch_id,
                error = %err,
                "Skipping unauthorized AgentHarborFS branch while aggregating task diff"
            );
            continue;
        }
        match state.agentharborfs_snapshots.diff_branch(&branch_id) {
            Ok(branch_diff) => {
                if !branch_diff.diff.trim().is_empty() {
                    diff_chunks.push(branch_diff.diff);
                }
                if !branch_diff.stat.trim().is_empty() {
                    stat_chunks.push(branch_diff.stat);
                }
                for file in branch_diff.files {
                    files_by_path
                        .entry(file.path.clone())
                        .and_modify(|existing| {
                            existing.lines_added += file.lines_added;
                            existing.lines_removed += file.lines_removed;
                            existing.binary |= file.binary;
                        })
                        .or_insert(file);
                }
            }
            Err(err) => {
                tracing::debug!(
                    task_id = %task_id,
                    branch_id = %branch_id,
                    error = %err,
                    "Skipping unavailable AgentHarborFS branch while aggregating task diff"
                );
            }
        }
    }

    if files_by_path.is_empty() && diff_chunks.is_empty() && stat_chunks.is_empty() {
        return Ok(None);
    }

    let files_changed = files_by_path.len();
    let lines_added = files_by_path.values().map(|file| file.lines_added).sum();
    let lines_removed = files_by_path.values().map(|file| file.lines_removed).sum();

    tracing::debug!(
        task_id = %task_id,
        files_changed,
        lines_added,
        lines_removed,
        "Task diff computed from AgentHarborFS branch snapshots"
    );

    Ok(Some(TaskDiffResponse {
        task_id: task_id.to_string(),
        workspace_path: workspace_path.to_string(),
        diff: diff_chunks.join("\n"),
        stat: stat_chunks.join("\n"),
        files_changed,
        lines_added,
        lines_removed,
        untracked_files: Vec::new(),
    }))
}

// =============================================================================
// Research Threads Endpoint
// =============================================================================

/// Get research threads for a task.
///
/// `GET /api/v1/tasks/{id}/research-threads`
///
/// Returns all sessions for the given task represented as research threads.
/// Each session's prompt is used as the thread query, and session status is
/// mapped to either "active" or "completed".
///
/// Currently returns ALL sessions for the task. Role-based filtering (to
/// return only sessions with a "research" role) will be added when the loop
/// driver tags sessions with role metadata.
pub async fn get_research_threads(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<ah_rest_api_contract::ResearchThreadsResponse>> {
    tracing::debug!(task_id = %task_id, "Fetching research threads");

    // Verify the task exists
    let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
    let task_id_typed = ah_local_db::TaskId(task_id.clone());
    let _task = task_store
        .get(&task_id_typed)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Get all sessions for this task
    let sessions = task_store
        .get_sessions(&task_id_typed)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list sessions: {e}")))?;

    // Look up prompts and map sessions to research threads
    let task_launch_params_store =
        ah_local_db::TaskLaunchParamsStore::for_database(state.db.as_ref(), &tenant_ctx);

    let mut threads = Vec::with_capacity(sessions.len());
    for session in &sessions {
        // Get the prompt from task launch params
        let query = match task_launch_params_store.get_by_session(&session.id).await {
            Ok(Some(params)) => params.prompt,
            _ => String::new(),
        };

        // Map session status to thread status. One vocabulary decides
        // "ended", so a `finished` research thread does not report itself as
        // still active.
        let status = if ah_notification_routing::lifecycle_of_status(&session.status)
            == ah_notification_routing::SessionLifecycle::Ended
        {
            "completed"
        } else {
            "active"
        };

        threads.push(ah_rest_api_contract::ResearchThread {
            id: session.id.clone(),
            query,
            status: status.to_string(),
        });
    }

    Ok(Json(ah_rest_api_contract::ResearchThreadsResponse {
        threads,
    }))
}

// =============================================================================
// Feature Catalog
// =============================================================================

/// Returns the feature catalog for a task.
///
/// Reads `.ah/loop-state/feature-catalog.json` from the task's workspace and
/// returns the features with status counts. If the file does not exist,
/// returns an empty response.
pub async fn get_features(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<ah_rest_api_contract::FeatureCatalogResponse>> {
    tracing::debug!(task_id = %task_id, "Fetching feature catalog");

    // Verify the task exists
    let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
    let task_id_typed = ah_local_db::TaskId(task_id.clone());
    let task = task_store
        .get(&task_id_typed)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Read feature-catalog.json from the task's workspace. The read is blocking
    // fs I/O, so run it on a blocking thread to keep the async worker free.
    // A hosted task's workspace is on its executor: the catalog is absent
    // rather than read from this server's disk.
    let features = if let Some(ws_path) =
        task.workspace_path.clone().filter(|_| task_workspace_readable(&state))
    {
        tokio::task::spawn_blocking(move || read_feature_catalog(&ws_path))
            .await
            .expect("read_feature_catalog must not panic")
    } else if task.workspace_path.is_some() {
        // A hosted task's catalog is read from its executor, and is empty
        // when that executor does not answer.
        hosted_loop_state_file(&state, &tenant_ctx, &task, "feature-catalog.json")
            .await
            .map(|(content, _)| parse_feature_catalog(&content))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    // Count features by status
    let mut by_status = ah_rest_api_contract::FeatureStatusCounts {
        proposed: 0,
        approved: 0,
        in_progress: 0,
        completed: 0,
        deferred: 0,
    };
    for feature in &features {
        match feature.status.as_str() {
            "proposed" => by_status.proposed += 1,
            "approved" => by_status.approved += 1,
            "in_progress" => by_status.in_progress += 1,
            "completed" => by_status.completed += 1,
            "deferred" => by_status.deferred += 1,
            _ => {} // ignore unknown statuses
        }
    }

    let total = features.len();

    Ok(Json(ah_rest_api_contract::FeatureCatalogResponse {
        features,
        total,
        by_status,
    }))
}

/// Read and parse `.ah/loop-state/feature-catalog.json` from a workspace path.
///
/// Returns an empty Vec if the file does not exist or cannot be parsed.
fn read_feature_catalog(workspace_path: &str) -> Vec<ah_rest_api_contract::FeatureEntry> {
    read_standard_loop_state_file(workspace_path, "feature-catalog.json")
        .map(|content| parse_feature_catalog(&content))
        .unwrap_or_default()
}

/// A `feature-catalog.json`'s features; none when it does not parse.
fn parse_feature_catalog(content: &str) -> Vec<ah_rest_api_contract::FeatureEntry> {
    serde_json::from_str::<Vec<ah_rest_api_contract::FeatureEntry>>(content).unwrap_or_default()
}

// =============================================================================
// Context Files Merge
// =============================================================================

use ah_semantic_index::{DocType, DocumentMeta, MatchType, RankedResult};

/// Validate a single context file path for safety.
///
/// Rejects paths that contain directory traversal (`..`), are absolute
/// (start with `/`), or resolve outside the workspace root.
fn validate_context_file_path(
    file_path: &str,
    workspace_path: &std::path::Path,
) -> Result<(), String> {
    if file_path.contains("..") {
        return Err(format!(
            "context_files path '{}' contains '..' (directory traversal not allowed)",
            file_path
        ));
    }
    if file_path.starts_with('/') {
        return Err(format!(
            "context_files path '{}' must be relative (starts with '/')",
            file_path
        ));
    }
    // Verify the joined path stays under workspace_path
    let joined = workspace_path.join(file_path);
    // Use lexical check: canonicalize may fail if file doesn't exist yet
    let canonical_ws =
        dunce::canonicalize(workspace_path).unwrap_or_else(|_| workspace_path.to_path_buf());
    let canonical_joined = dunce::canonicalize(&joined).unwrap_or_else(|_| joined.clone());
    if !canonical_joined.starts_with(&canonical_ws) {
        return Err(format!(
            "context_files path '{}' resolves outside the workspace",
            file_path
        ));
    }
    Ok(())
}

/// Merge client-provided context files with automatic semantic search results.
///
/// Client files are given priority (score 1.0) and prepended before automatic
/// results. Duplicates (same `source_path`) are removed from the automatic set.
fn merge_context_files(
    context_files: &[String],
    semantic_results: &[RankedResult],
    workspace_path: &std::path::Path,
) -> Result<Vec<RankedResult>, String> {
    let mut client_results = Vec::new();

    for file_path in context_files {
        validate_context_file_path(file_path, workspace_path)?;

        // Read a snippet from the file (first 500 chars) for the prompt context.
        // A link in the workspace is followed to a place in it.
        let snippet = WorkspaceFiles::open(workspace_path)
            .and_then(|workspace| {
                // `./` names the same place.
                let path: PathBuf = std::path::Path::new(file_path)
                    .components()
                    .filter(|part| !matches!(part, std::path::Component::CurDir))
                    .collect();
                workspace.read(&path, CONTEXT_FILE_LIMIT, Links::Inside, |_| true)
            })
            .and_then(|bytes| String::from_utf8(bytes).map_err(std::io::Error::other))
            .map(|content| {
                let truncated: String = content.chars().take(500).collect();
                if content.len() > 500 {
                    format!("{}...", truncated)
                } else {
                    truncated
                }
            })
            .unwrap_or_else(|_| "(file not readable)".to_string());

        // Derive title from filename
        let title = std::path::Path::new(file_path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| file_path.to_string());

        client_results.push(RankedResult {
            document: DocumentMeta {
                id: file_path.to_string(),
                source_path: file_path.to_string(),
                doc_type: DocType::Spec,
                title,
                last_modified: String::new(),
                tags: vec![],
            },
            score: 1.0,
            snippet,
            match_type: MatchType::Keyword,
            section: None,
        });
    }

    // Collect client source paths for deduplication
    let client_paths: std::collections::HashSet<String> =
        client_results.iter().map(|r| r.document.source_path.clone()).collect();

    // Append automatic results, skipping duplicates
    let mut merged = client_results;
    for result in semantic_results {
        if !client_paths.contains(&result.document.source_path) {
            merged.push(result.clone());
        }
    }

    Ok(merged)
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::AgentSoftwareBuild;
    use std::io::Write;

    /// A hosted deployment places every native task on an organization's own
    /// executor: task creation refuses a restriction that launch drops,
    /// naming the key, before the task is placed; the same task with the
    /// server's own defaults is accepted.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_hosted_task_is_refused_a_restriction_its_launch_drops() {
        let mut state =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies")
                .into_state();
        state.config.deployment_mode = DeploymentMode::MultiTenant;
        state.config.platform.enabled = true;
        state.config.platform.byo_executor_enabled = true;
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'Hosted', 'hosted-task', \
             'active') ON CONFLICT(id) DO NOTHING",
        )
        .bind(TenantContext::default().org_id().as_str())
        .execute(state.db.pool())
        .await
        .expect("the organization");
        let create = |sandbox: serde_json::Value| {
            let body = serde_json::json!({
                "prompt": "a hosted task",
                "repo": { "mode": "none" },
                "runtime": { "type": "local" },
                "agents": [{
                    "type": "claude",
                    "version": "latest",
                    "count": 1,
                    "settings": { "model": "sonnet" },
                }],
                "output": { "format": "text", "flavor": "native" },
                "sandbox": sandbox,
            })
            .to_string();
            let state = state.clone();
            async move {
                create_task_from_body(
                    state,
                    TenantContext::default(),
                    TeamContext::new(TenantContext::default(), None),
                    crate::middleware::tenant::AuthenticatedTenantPrincipal::default(),
                    body.as_bytes(),
                    crate::admission::TaskLaunchOrigin::manual(None),
                )
                .await
            }
        };
        for (sandbox, key) in [
            (
                serde_json::json!({"blacklist-paths": ["/srv/hidden"]}),
                "sandbox.blacklist-paths",
            ),
            (
                serde_json::json!({"read-only-workspace": true}),
                "sandbox.read-only-workspace",
            ),
        ] {
            match create(sandbox).await {
                Err(ServerError::BadRequest(text)) => assert!(
                    text.starts_with(key) && text.contains("enrolled executor"),
                    "{key}: {text}"
                ),
                Err(other) => panic!("{key}: {other:?}"),
                Ok(_) => panic!("{key}: a hosted task was created with it"),
            }
        }
        if let Err(error) = create(serde_json::json!({"allow-network": false})).await {
            assert!(
                !error.to_string().contains("enrolled executor: the executor's launch"),
                "{error:?}"
            );
        }
    }

    /// A task without an agent keeps its sandbox nowhere, so creating one that
    /// names a sandbox setting is refused by the setting's name, with no task
    /// left behind. The controls: the same settings with an agent, whose
    /// session keeps them, and a task without an agent that names none.
    ///
    /// Falsifying mutation: `create_task_from_body` does not call
    /// `refuse_sandbox_settings_nobody_keeps`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_task_without_an_agent_is_refused_a_sandbox_setting_nobody_keeps() {
        let state =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies")
                .into_state();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'Agentless', 'agentless', \
             'active') ON CONFLICT(id) DO NOTHING",
        )
        .bind(TenantContext::default().org_id().as_str())
        .execute(state.db.pool())
        .await
        .expect("the organization");
        let workspace = tempfile::tempdir().expect("a workspace");
        let body = |agents: serde_json::Value, sandbox: Option<&serde_json::Value>| {
            let mut body = serde_json::json!({
                "prompt": "a task a program will use",
                "repo": { "mode": "none" },
                "runtime": { "type": "local" },
                "workspace_path": workspace.path(),
                "working_copy_mode": "in_place",
                "agents": agents,
                "output": { "format": "text", "flavor": "native" },
            });
            if let Some(sandbox) = sandbox {
                body["sandbox"] = sandbox.clone();
            }
            body.to_string()
        };
        let create = |body: String| {
            let state = state.clone();
            async move {
                create_task_from_body(
                    state,
                    TenantContext::default(),
                    TeamContext::new(TenantContext::default(), None),
                    crate::middleware::tenant::AuthenticatedTenantPrincipal::default(),
                    body.as_bytes(),
                    crate::admission::TaskLaunchOrigin::manual(None),
                )
                .await
            }
        };
        let tasks = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tasks")
                .fetch_one(state.db.pool())
                .await
                .expect("count the tasks")
        };
        let before = tasks().await;
        for (sandbox, setting) in [
            (
                serde_json::json!({"ro-paths": ["/srv/kept"]}),
                "sandbox.ro-paths",
            ),
            (
                serde_json::json!({"rw-paths": ["/srv/shared"]}),
                "sandbox.rw-paths",
            ),
            (
                serde_json::json!({"read-only-workspace": true}),
                "sandbox.read-only-workspace",
            ),
            (
                serde_json::json!({"mode": "static"}),
                "sandbox.mode \"static\"",
            ),
            (
                serde_json::json!({"mode": "static", "blacklist-paths": ["/srv/hidden"]}),
                "sandbox.blacklist-paths, sandbox.mode \"static\"",
            ),
            (
                serde_json::json!({"mode": "static", "overlay-paths": ["/srv/cache"]}),
                "sandbox.overlay-paths, sandbox.mode \"static\"",
            ),
            (
                serde_json::json!({
                    "blacklist-paths": ["/srv/hidden"],
                    "overlay-paths": ["/srv/cache"],
                    "ro-paths": ["/srv/kept"],
                }),
                "sandbox.blacklist-paths, sandbox.overlay-paths, sandbox.ro-paths",
            ),
        ] {
            let refused = create(body(serde_json::json!([]), Some(&sandbox))).await;
            assert!(
                matches!(&refused, Err(ServerError::BadRequest(reason))
                if reason.starts_with(&format!(
                    "{setting} is not supported for a task without an agent"
                ))),
                "a task without an agent must be refused {setting} by name: {refused:?}"
            );
            assert_eq!(
                tasks().await,
                before,
                "{setting}: a refused task was recorded"
            );

            let mut kept = minimal_create_task_request();
            kept.agents = vec![test_agent_choice(AgentSoftware::Claude)];
            kept.sandbox = Some(serde_json::from_value(sandbox).expect("a sandbox"));
            assert!(
                refuse_sandbox_settings_nobody_keeps(&kept).is_ok(),
                "{setting}: the agent's session keeps it"
            );
        }

        for ordinary in [None, Some(serde_json::json!({"allow-network": false}))] {
            create(body(serde_json::json!([]), ordinary.as_ref()))
                .await
                .expect("an ordinary task without an agent is created");
        }
        assert_eq!(tasks().await, before + 2);
    }

    /// A launch that stopped after its contract was persisted and
    /// before its task existed is not finished by its retry when the contract
    /// leaves a repository out. The check stands before the task is placed,
    /// so it also holds for a task an enrolled executor would run.
    ///
    /// Negative control: the same retry under a contract that leaves nothing
    /// out gets past the check.
    ///
    /// Falsifying mutation: removing the check from the retry's arm of
    /// `create_task_from_body`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_retry_of_a_launch_that_leaves_repositories_out_is_refused() {
        let state =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies")
                .into_state();
        let tenant = TenantContext::default();
        let workspace = tempfile::tempdir().expect("a workspace");
        let body = serde_json::json!({
            "prompt": "a task from a starting point",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "workspace_path": workspace.path(),
            "agents": [{
                "type": "claude",
                "version": "latest",
                "count": 1,
                "settings": { "model": "sonnet" },
            }],
            "output": { "format": "text", "flavor": "native" },
        })
        .to_string();
        let request: CreateTaskRequest = serde_json::from_str(&body).expect("a request");
        let scope = crate::admission::AdmissionScope {
            org_id: tenant.org_id().as_ref().to_string(),
            team_id: None,
            principal: None,
        };
        for left_out in [vec!["gamma"], Vec::new()] {
            let key = format!("stopped-{}", left_out.len());
            let origin = crate::admission::TaskLaunchOrigin::manual(Some(key));
            let admitted = crate::admission::admit_task_request(&state, &scope, &request, &origin)
                .await
                .expect("admitted");
            let crate::admission::TaskAdmission::Fresh { prepared, .. } = admitted else {
                panic!("the key was used before");
            };
            let contraction = serde_json::from_value(serde_json::json!({
                "startingPoint": "trio",
                "artifact": "sha256:artifact",
                "cacheMode": "composable",
                "remainingRepositories": ["alpha"],
                "removedRepositories": left_out,
            }))
            .expect("a contraction");
            let task = uuid::Uuid::new_v4().to_string();
            prepared
                .recording(contraction)
                .persist(&state.db, Some(&task), None)
                .await
                .expect("persist the contract");

            let retried = create_task_from_body(
                state.clone(),
                tenant.clone(),
                TeamContext::new(tenant.clone(), None),
                crate::middleware::tenant::AuthenticatedTenantPrincipal::default(),
                body.as_bytes(),
                origin,
            )
            .await;
            let refused = matches!(
                &retried,
                Err(ServerError::AdmissionRefused { diagnostics })
                    if diagnostics.iter().any(|diagnostic| diagnostic.code
                        == ah_rest_api_contract::DiagnosticCode::NamedStartingPointLeavesRepositoriesOut)
            );
            assert_eq!(
                refused,
                !left_out.is_empty(),
                "the retry of a launch that leaves out {left_out:?}: {:?}",
                retried.map(|(status, _)| status)
            );
            let exists = TaskStore::for_database(state.db.as_ref(), &tenant)
                .get(&TaskId(task))
                .await
                .expect("read the task")
                .is_some();
            assert!(
                left_out.is_empty() || !exists,
                "the refused retry created its task"
            );
        }
    }

    /// On a server for several people, without its administrator's setting,
    /// an `agent-harbor` task, which this handler starts itself rather than
    /// through the executor, is refused at creation, naming the setting.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_agent_harbor_task_on_a_server_for_several_people_is_refused_at_creation() {
        let mut state =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies")
                .into_state();
        state.config.deployment_mode = DeploymentMode::MultiTenant;
        let body = serde_json::json!({
            "prompt": "an orchestrated task",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "agents": [{
                "type": "claude",
                "version": "latest",
                "count": 1,
                "settings": { "model": "sonnet" },
            }],
            "output": { "format": "text", "flavor": "native" },
            "taskExecutor": { "engine": "agent-harbor" },
        })
        .to_string();
        let refused = match create_task_from_body(
            state,
            TenantContext::default(),
            TeamContext::new(TenantContext::default(), None),
            crate::middleware::tenant::AuthenticatedTenantPrincipal::default(),
            body.as_bytes(),
            crate::admission::TaskLaunchOrigin::manual(None),
        )
        .await
        {
            Err(ServerError::BadRequest(text)) => text,
            Err(other) => format!("{other:?}"),
            Ok(_) => String::new(),
        };
        assert!(
            refused.contains(crate::hosted_placement::RUN_TASKS_OF_OTHER_PEOPLE_KEY),
            "an agent-harbor task must be refused at creation, naming the setting: {refused:?}"
        );
    }

    struct TestLog {
        path: std::path::PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-rest-task-handler-test-logs");
            std::fs::create_dir_all(&dir).expect("create test log dir");
            let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::File::create(&path).expect("create test log file");
            Self { path, file }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    /// An injected default provider is declared in the dialect the AGENT
    /// speaks, not always Anthropic.
    ///
    /// `execution.default_llm_provider_url` is one endpoint, but `api_style`
    /// tells the launcher which wire protocol the agent will use against it,
    /// and that is the agent's property. Declaring an OpenAI-dialect agent as
    /// Anthropic does not fail where it is written: the launcher configures the
    /// wrong provider, the agent falls back to whatever credentials it can find
    /// for itself, and the session never reaches the deployment's proxy at all
    /// — which on a developer's machine is a request to a REAL provider with a
    /// real key. Asserted per agent because the list is the thing that rots.
    #[test]
    #[serial_test::parallel(env)]
    fn an_injected_default_provider_speaks_the_agents_own_dialect() {
        for openai_dialect in [
            AgentSoftware::Codex,
            AgentSoftware::Opencode,
            AgentSoftware::Grok,
            AgentSoftware::Qwen,
            AgentSoftware::Goose,
            AgentSoftware::Copilot,
        ] {
            assert_eq!(
                default_api_style_for_agent(openai_dialect),
                LlmApiStyle::OpenAi,
                "{openai_dialect:?} speaks the OpenAI dialect"
            );
        }
        assert_eq!(
            default_api_style_for_agent(AgentSoftware::Claude),
            LlmApiStyle::Anthropic
        );
    }

    /// Agents that AGREE settle the style; agents that disagree keep the
    /// historical default, whatever order they were listed in.
    ///
    /// The order matters because the styles are deduplicated: a rule that only
    /// collapsed ADJACENT equals would call `[claude, codex, claude]` three
    /// different styles and `[claude, claude, codex]` two, so whether a request
    /// "disagrees" would depend on how the caller happened to spell it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_requests_style_is_settled_by_agreement_not_by_agent_order() {
        let request = |softwares: &[AgentSoftware]| -> CreateTaskRequest {
            let mut request = minimal_create_task_request();
            request.agents = softwares.iter().copied().map(test_agent_choice).collect();
            request
        };

        assert_eq!(
            default_api_style_for_request(&request(&[AgentSoftware::Codex, AgentSoftware::Grok])),
            LlmApiStyle::OpenAi,
            "two OpenAI-dialect agents agree"
        );
        assert_eq!(
            default_api_style_for_request(&request(&[AgentSoftware::Claude])),
            LlmApiStyle::Anthropic
        );
        assert_eq!(
            default_api_style_for_request(&request(&[])),
            LlmApiStyle::Anthropic,
            "a request that names no agent keeps the historical default"
        );
        for mixed in [
            vec![
                AgentSoftware::Claude,
                AgentSoftware::Codex,
                AgentSoftware::Claude,
            ],
            vec![
                AgentSoftware::Claude,
                AgentSoftware::Claude,
                AgentSoftware::Codex,
            ],
            vec![
                AgentSoftware::Codex,
                AgentSoftware::Claude,
                AgentSoftware::Claude,
            ],
        ] {
            assert_eq!(
                default_api_style_for_request(&request(&mixed)),
                LlmApiStyle::Anthropic,
                "agents that disagree keep the default however they are ordered: {mixed:?}"
            );
        }
    }

    /// The smallest `CreateTaskRequest` the contract accepts.
    fn minimal_create_task_request() -> CreateTaskRequest {
        serde_json::from_value(serde_json::json!({
            "prompt": "probe",
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "output": {"format": "text", "flavor": "native"},
            "agents": [],
        }))
        .expect("a minimal task request is deserializable")
    }

    fn test_agent_choice(software: AgentSoftware) -> AgentChoice {
        AgentChoice {
            agent: AgentSoftwareBuild {
                software,
                version: "latest".to_string(),
            },
            model: "test-model".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }
    }

    /// `managerFeed` names a process of the Manager's baseline conversation:
    /// only the Manager's own launch of Claude Code on this server may carry
    /// it, a malformed one is refused saying why, and a launch without it is
    /// untouched (`validate_manager_feed`).
    #[test]
    fn a_manager_feed_launch_is_the_managers_own() {
        let feed = serde_json::json!({
            "conversation": "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f",
            "launch": "fork",
            "stateDir": "/var/lib/ah/manager-feed",
        });
        let request_with = |software: AgentSoftware, setting: serde_json::Value| {
            let mut request = minimal_create_task_request();
            let mut agent = test_agent_choice(software);
            agent.settings.insert("managerFeed".to_string(), setting);
            request.agents.push(agent);
            request
        };
        let refusal = |result: ServerResult<()>| match result {
            Err(ServerError::BadRequest(message)) => message,
            other => panic!("expected a 400, got {other:?}"),
        };

        let mut plain = minimal_create_task_request();
        plain.agents.push(test_agent_choice(AgentSoftware::Claude));
        assert!(validate_manager_feed(&plain, LaunchCallerKind::Manual, false).is_ok());

        let claude = request_with(AgentSoftware::Claude, feed.clone());
        assert!(validate_manager_feed(&claude, LaunchCallerKind::Manager, false).is_ok());
        for caller in [
            LaunchCallerKind::Manual,
            LaunchCallerKind::Schedule,
            LaunchCallerKind::Conversation,
        ] {
            let message = refusal(validate_manager_feed(&claude, caller, false));
            assert!(
                message.contains("only the Manager's own launches"),
                "{caller:?}: {message}"
            );
        }
        let message = refusal(validate_manager_feed(
            &claude,
            LaunchCallerKind::Manager,
            true,
        ));
        assert!(message.contains("enrolled executor"), "{message}");

        let codex = request_with(AgentSoftware::Codex, feed.clone());
        let message = refusal(validate_manager_feed(
            &codex,
            LaunchCallerKind::Manager,
            false,
        ));
        assert!(message.contains("Claude Code conversation"), "{message}");

        let malformed = request_with(AgentSoftware::Claude, serde_json::json!({"launch": "fork"}));
        let message = refusal(validate_manager_feed(
            &malformed,
            LaunchCallerKind::Manager,
            false,
        ));
        assert!(
            message.contains("settings.managerFeed: conversation"),
            "{message}"
        );
    }

    /// `allowedTools` is accepted only for agents whose launcher enforces it,
    /// only with an explicit agent, and only with non-blank entries; a task
    /// without it is untouched (`validate_allowed_tools`).
    #[test]
    fn allowed_tools_are_refused_where_the_launch_could_not_enforce_them() {
        let mut request = minimal_create_task_request();
        assert!(
            validate_allowed_tools(&request, false).is_ok(),
            "no list, nothing to refuse"
        );

        request.allowed_tools = Some(vec!["Read".to_string()]);
        let refused = validate_allowed_tools(&request, false).expect_err("no agent named");
        assert!(refused.to_string().contains("explicit agent"), "{refused}");

        request.agents = vec![test_agent_choice(AgentSoftware::Claude)];
        assert!(
            validate_allowed_tools(&request, false).is_ok(),
            "claude enforces the list"
        );

        request.agents.push(test_agent_choice(AgentSoftware::Codex));
        let refused =
            validate_allowed_tools(&request, false).expect_err("codex does not enforce it");
        assert!(refused.to_string().contains("'codex'"), "{refused}");

        request.agents = vec![test_agent_choice(AgentSoftware::Claude)];
        request.allowed_tools = Some(vec!["Read".to_string(), "  ".to_string()]);
        assert!(
            validate_allowed_tools(&request, false).is_err(),
            "a blank entry is refused"
        );

        request.allowed_tools = Some(Vec::new());
        assert!(
            validate_allowed_tools(&request, false).is_ok(),
            "an empty list is a list: no tools"
        );

        // A session placed on an enrolled executor, and an orchestrated
        // engine's sub-sessions, would launch without the list: refused.
        request.allowed_tools = Some(vec!["Read".to_string()]);
        let refused =
            validate_allowed_tools(&request, true).expect_err("placed on an enrolled executor");
        assert!(
            refused.to_string().contains("enrolled executor"),
            "{refused}"
        );
        for engine in [
            TaskExecutorEngineConfig::AgentHarbor,
            TaskExecutorEngineConfig::ManagerHarness,
        ] {
            request.task_executor = Some(ah_rest_api_contract::TaskExecutorRequest {
                engine,
                nodejs_interpreter: None,
            });
            let refused = validate_allowed_tools(&request, false).expect_err("orchestrated engine");
            assert!(refused.to_string().contains("engine 'native'"), "{refused}");
        }
        request.task_executor = Some(ah_rest_api_contract::TaskExecutorRequest::native());
        assert!(
            validate_allowed_tools(&request, false).is_ok(),
            "an explicit native engine"
        );
    }

    /// A read-only workspace is refused for an agent launched over ACP, whose
    /// launcher carries no sandbox posture.
    #[test]
    fn a_read_only_workspace_is_refused_for_an_acp_launch() {
        let mut request = minimal_create_task_request();
        request.agents = vec![test_agent_choice(AgentSoftware::Claude)];
        request.sandbox = Some(ah_rest_api_contract::SandboxConfig {
            read_only_workspace: Some(true),
            ..Default::default()
        });
        assert!(validate_sandbox_posture(&request).is_ok());
        request.agents = vec![test_agent_choice(AgentSoftware::Acp)];
        assert!(validate_sandbox_posture(&request).is_err());
        request.sandbox.as_mut().expect("sandbox").read_only_workspace = None;
        assert!(
            validate_sandbox_posture(&request).is_ok(),
            "nothing to enforce"
        );
    }

    /// With no agent named, the loop driver takes one with its own launcher.
    #[test]
    fn the_loop_drivers_default_agent_has_its_own_launcher() {
        assert!(loop_driver_agent_for_choices(&[]).has_direct_launcher());
    }

    /// `sandbox.profile = "disabled"` beside any other `sandbox` key is a 400
    /// naming every such key in its wire spelling; `disabled` alone, no
    /// sandbox, and another profile with posture keys are not refused here
    /// (Sandbox Profiles SBP-M3, approved 2026-12-02).
    #[test]
    fn a_disabled_sandbox_with_posture_keys_is_refused_naming_them() {
        use ah_rest_api_contract::{SandboxConfig, SandboxLimits};
        let refusal = |sandbox: &SandboxConfig| match refuse_posture_with_disabled_sandbox(
            Some(sandbox),
            None,
        ) {
            Err(ServerError::BadRequest(message)) => message,
            other => panic!("expected a 400, got {other:?}"),
        };
        let disabled = SandboxConfig {
            profile: Some("disabled".to_string()),
            ..Default::default()
        };
        assert!(refuse_posture_with_disabled_sandbox(Some(&disabled), None).is_ok());
        assert!(refuse_posture_with_disabled_sandbox(None, None).is_ok());
        let sudo = ah_rest_api_contract::SudoConfig::default();
        assert!(
            refuse_posture_with_disabled_sandbox(None, Some(&sudo)).is_ok(),
            "a top-level sudo with no sandbox request keeps today's behaviour"
        );
        // A top-level `sudo` is a posture key in the request as sent.
        match refuse_posture_with_disabled_sandbox(Some(&disabled), Some(&sudo)) {
            Err(ServerError::BadRequest(message)) => {
                assert!(message.contains("remove sudo"), "{message}")
            }
            other => panic!("expected a 400 for a top-level sudo, got {other:?}"),
        }

        let message = refusal(&SandboxConfig {
            allow_network: Some(true),
            rw_paths: vec!["/srv/cache".to_string()],
            ..disabled.clone()
        });
        assert!(message.contains("sandbox.allow-network"), "{message}");
        assert!(message.contains("sandbox.rw-paths"), "{message}");
        assert!(!message.contains("sandbox.profile,"), "{message}");
        // A key set to its default value is still a key the caller sent.
        let message = refusal(&SandboxConfig {
            allow_network: Some(false),
            ..disabled.clone()
        });
        assert!(message.contains("sandbox.allow-network"), "{message}");
        let message = refusal(&SandboxConfig {
            limits: Some(SandboxLimits {
                pids_max: Some(64),
                ..Default::default()
            }),
            ..disabled.clone()
        });
        assert!(message.contains("sandbox.limits"), "{message}");

        for profile in [None, Some("local".to_string())] {
            let sandboxed = SandboxConfig {
                profile,
                allow_network: Some(true),
                rw_paths: vec!["/srv/cache".to_string()],
                ..Default::default()
            };
            assert!(refuse_posture_with_disabled_sandbox(Some(&sandboxed), None).is_ok());
            assert!(
                refuse_posture_with_disabled_sandbox(Some(&sandboxed), Some(&sudo)).is_ok(),
                "a sandboxed profile with a top-level sudo keeps today's behaviour"
            );
        }
    }

    /// `blacklist-paths` and `ro-paths` are accepted only where the launch can
    /// enforce them: `blacklist-paths` in the static posture (the dynamic one
    /// hides nothing), neither for an agent launched over ACP, and each entry an
    /// absolute directory. Before, `blacklist-paths` was accepted whatever it
    /// held and never reached the sandbox.
    #[cfg(target_os = "linux")] // elsewhere no mode hides a path
    #[test]
    fn hidden_and_read_only_paths_are_refused_where_they_could_not_be_enforced() {
        let static_sandbox =
            |blacklist: &[&str], ro: &[&str]| ah_rest_api_contract::SandboxConfig {
                mode: Some(ah_rest_api_contract::SandboxMode::Static),
                blacklist_paths: blacklist.iter().map(|s| s.to_string()).collect(),
                ro_paths: ro.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            };
        let refusal = |request: &CreateTaskRequest| match validate_sandbox_posture(request) {
            Err(ServerError::BadRequest(message)) => message,
            other => panic!("expected a 400, got {other:?}"),
        };
        let mut request = minimal_create_task_request();
        request.agents = vec![test_agent_choice(AgentSoftware::Claude)];
        request.sandbox = Some(static_sandbox(
            &["/srv/traces", "/home/operator"],
            &["/srv/traces/own"],
        ));
        assert!(
            validate_sandbox_posture(&request).is_ok(),
            "the positive control"
        );

        request.sandbox.as_mut().expect("sandbox").mode =
            Some(ah_rest_api_contract::SandboxMode::Dynamic);
        assert!(
            refusal(&request).contains("static"),
            "a dynamic posture hides nothing"
        );
        request.sandbox.as_mut().expect("sandbox").mode = None;
        assert!(
            refusal(&request).contains("static"),
            "the default posture is dynamic"
        );

        for (blacklist, ro, expected) in [
            (&["~/.ssh"][..], &[][..], "not an absolute path"),
            (&["/srv/../etc"][..], &[][..], "'..'"),
            (&[][..], &["relative"][..], "sandbox.ro-paths"),
            (&["/"][..], &[][..], "root directory"),
        ] {
            request.sandbox = Some(static_sandbox(blacklist, ro));
            let message = refusal(&request);
            assert!(
                message.contains(expected),
                "{blacklist:?} {ro:?}: {message}"
            );
        }

        request.sandbox = Some(ah_rest_api_contract::SandboxConfig {
            ro_paths: vec!["/srv/traces/own".to_string()],
            ..Default::default()
        });
        assert!(
            validate_sandbox_posture(&request).is_ok(),
            "ro-paths work in either posture"
        );
        request.agents = vec![test_agent_choice(AgentSoftware::Acp)];
        assert!(refusal(&request).contains("sandbox.ro-paths is not supported"));
        request.sandbox = Some(static_sandbox(&["/srv/traces"], &[]));
        assert!(refusal(&request).contains("an agent launched over ACP does not apply"));
    }

    /// `overlay-paths` is accepted only where the launch applies it, as
    /// `blacklist-paths` is: in the static posture, and not for an agent
    /// launched over ACP. An empty list asks for nothing.
    #[cfg(target_os = "linux")]
    #[test]
    fn overlaid_paths_are_refused_where_the_launch_does_not_apply_them() {
        use ah_rest_api_contract::SandboxMode::{Dynamic, Static};
        let mut request = minimal_create_task_request();
        request.agents = vec![test_agent_choice(AgentSoftware::Claude)];
        let sandbox = |mode, overlay: &[&str]| ah_rest_api_contract::SandboxConfig {
            mode,
            overlay_paths: overlay.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        for mode in [None, Some(Dynamic)] {
            request.sandbox = Some(sandbox(mode, &["/srv/cache"]));
            match validate_sandbox_posture(&request) {
                Err(ServerError::BadRequest(why)) => assert!(
                    why.contains("sandbox.overlay-paths names \"/srv/cache\"")
                        && why.contains("the static mode"),
                    "{mode:?}: {why}"
                ),
                other => panic!("{mode:?}: expected a 400, got {other:?}"),
            }
            request.sandbox = Some(sandbox(mode, &[]));
            assert!(
                validate_sandbox_posture(&request).is_ok(),
                "{mode:?}: an empty list"
            );
        }
        request.sandbox = Some(sandbox(Some(Static), &["/srv/cache"]));
        assert!(
            validate_sandbox_posture(&request).is_ok(),
            "the positive control"
        );
        request.sandbox = Some(sandbox(Some(Static), &["~/.cache"]));
        assert!(
            validate_sandbox_posture(&request).is_err(),
            "an entry names one absolute directory"
        );
        request.sandbox = Some(sandbox(Some(Static), &["/srv/cache"]));
        request.agents = vec![test_agent_choice(AgentSoftware::Acp)];
        match validate_sandbox_posture(&request) {
            Err(ServerError::BadRequest(why)) => {
                assert!(
                    why.contains("an agent launched over ACP does not apply"),
                    "{why}"
                );
            }
            other => panic!("over ACP: expected a 400, got {other:?}"),
        }
    }

    fn write_matching_task_config(
        run_dir: &std::path::Path,
        task_id: &str,
        parent_session_id: Option<&str>,
    ) {
        let mut config = serde_json::json!({
            "taskId": task_id,
        });
        if let Some(parent_session_id) = parent_session_id {
            config["parentSessionId"] = serde_json::json!(parent_session_id);
        }
        std::fs::write(run_dir.join("task-config.json"), config.to_string())
            .expect("task config file");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_harbor_loop_agent_uses_first_requested_agent() {
        assert_eq!(
            loop_driver_agent_for_choices(&[test_agent_choice(AgentSoftware::Codex)]),
            AgentSoftware::Codex
        );
        assert_eq!(
            loop_driver_agent_for_choices(&[test_agent_choice(AgentSoftware::Claude)]),
            AgentSoftware::Claude
        );
        assert_eq!(loop_driver_agent_for_choices(&[]), AgentSoftware::Codex);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_harbor_loop_model_uses_first_concrete_model() {
        assert_eq!(
            loop_driver_model_for_choices(&[test_agent_choice(AgentSoftware::Codex)]),
            Some("test-model".to_string())
        );

        let mut default_agent = test_agent_choice(AgentSoftware::Codex);
        default_agent.model = "default".to_string();
        assert_eq!(loop_driver_model_for_choices(&[default_agent]), None);
        assert_eq!(loop_driver_model_for_choices(&[]), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agent_harbor_loop_title_uses_root_task_label() {
        let mut labels = std::collections::HashMap::new();
        labels.insert(
            "agentHarbor.taskTitle".to_string(),
            " Implement greeting helper ".to_string(),
        );
        assert_eq!(
            loop_driver_task_title_from_labels(&labels),
            Some("Implement greeting helper".to_string())
        );

        labels.clear();
        labels.insert(
            "agentHarborTaskTitle".to_string(),
            "Legacy title".to_string(),
        );
        assert_eq!(
            loop_driver_task_title_from_labels(&labels),
            Some("Legacy title".to_string())
        );

        labels.insert("agentHarbor.taskTitle".to_string(), "   ".to_string());
        assert_eq!(
            loop_driver_task_title_from_labels(&labels),
            Some("Legacy title".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_response_projects_loop_driver_state_from_dump_directory() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-02T22-14-58Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "CUSTOM",
                "iteration": 7,
                "phase": "implementation",
                "executiveSummary": "Fixing grouped Rust failures",
                "sessionIds": ["session-1"]
            })
            .to_string(),
        )
        .expect("loop-state file");

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let response = task_response_from_parts(task, 1, Vec::new());

        assert_eq!(response.loop_type, ah_rest_api_contract::LoopType::Custom);
        assert_eq!(response.iteration, 7);
        assert_eq!(response.phase.as_deref(), Some("implementation"));
        assert_eq!(
            response.executive_summary.as_deref(),
            Some("Fixing grouped Rust failures")
        );
        assert_eq!(response.loop_state["loopId"], "loop-test");
        assert_eq!(response.loop_state["sessionIds"][0], "session-1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_response_ignores_unmatched_loop_driver_dump_directory() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-04T02-16-54Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "other-task", Some("other-startup-session"));
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "stale-loop",
                "strategy": "CUSTOM",
                "iteration": 4,
                "phase": "completed",
                "sessionIds": ["stale-session"]
            })
            .to_string(),
        )
        .expect("loop-state file");

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let response = task_response_from_parts(task, 0, Vec::new());

        assert_eq!(response.loop_type, ah_rest_api_contract::LoopType::OneOff);
        assert_eq!(response.iteration, 0);
        assert_eq!(response.phase, None);
        assert_eq!(response.loop_state, serde_json::Value::Null);
        assert_eq!(
            response.session_count, 0,
            "GET /tasks/:id must not count stale sessions from another task's loop dump"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_response_merges_store_session_ids_when_loop_driver_state_is_stale() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-03T10-22-25Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "CUSTOM",
                "iteration": 0,
                "phase": "implementation",
                "activeSessionId": "session-1",
                "sessionIds": []
            })
            .to_string(),
        )
        .expect("loop-state file");

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let response = task_response_from_parts(
            task,
            2,
            vec!["session-1".to_string(), "session-2".to_string()],
        );

        assert_eq!(response.session_count, 2);
        assert_eq!(response.loop_state["activeSessionId"], "session-1");
        assert_eq!(
            response.loop_state["sessionIds"],
            serde_json::json!(["session-1", "session-2"]),
            "GET /tasks/:id should not hide sessions just because loop-state.json lagged"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_response_projects_store_session_ids_without_loop_state_file() {
        let _log = TestLog::new("task-response-store-session-ids-without-loop-state");
        let temp = tempfile::tempdir().expect("temp workspace");
        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let response = task_response_from_parts(
            task,
            2,
            vec!["session-a".to_string(), "session-b".to_string()],
        );

        assert_eq!(response.session_count, 2);
        assert_eq!(
            response.loop_state["sessionIds"],
            serde_json::json!(["session-a", "session-b"]),
            "GET /api/v1/tasks must expose DB-linked session IDs even before the loop driver writes loop-state.json"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_response_counts_loop_state_parent_session_when_db_link_is_missing() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-04T02-16-54Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "CUSTOM",
                "iteration": 0,
                "phase": "completed",
                "sessionIds": []
            })
            .to_string(),
        )
        .expect("loop-state file");
        write_matching_task_config(&run_dir, "task-test", Some("startup-session"));

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "completed".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let response = task_response_from_parts(task, 0, Vec::new());

        assert_eq!(
            response.session_count, 1,
            "GET /tasks/:id should count the same loop-state parent session that /tasks/:id/sessions can list"
        );
        assert_eq!(
            response.loop_state["sessionIds"],
            serde_json::json!(["startup-session"])
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn pending_task_projects_terminal_sessions_without_finishing_live_loop() {
        use ah_rest_api_contract::TaskStatus;
        let mut log = TestLog::new("pending-task-terminal-projection");
        writeln!(
            log.file,
            "pending task: success/failure/stop/cancellation and live-loop guard"
        )
        .unwrap();
        for (session, expected) in [
            (SessionStatus::Completed, TaskStatus::Completed),
            (SessionStatus::Failed, TaskStatus::Failed),
            (SessionStatus::Stopped, TaskStatus::Failed),
            (SessionStatus::Cancelled, TaskStatus::Cancelled),
        ] {
            assert_eq!(
                reconcile_task_status_with_session_statuses(TaskStatus::Pending, &[session], None),
                expected
            );
        }
        assert_eq!(
            reconcile_task_status_with_session_statuses(
                TaskStatus::Pending,
                &[SessionStatus::Completed],
                Some("implementing")
            ),
            TaskStatus::Pending
        );
        assert_eq!(
            reconcile_task_status_with_session_statuses(TaskStatus::Pending, &[], None),
            TaskStatus::Pending
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_status_stays_running_while_any_session_is_active() {
        assert_eq!(
            reconcile_task_status_with_session_statuses(
                ah_rest_api_contract::TaskStatus::Completed,
                &[SessionStatus::Running],
                None
            ),
            ah_rest_api_contract::TaskStatus::Running,
            "GET /tasks/:id must not report completed while a linked loop-driver session is still active"
        );
        assert_eq!(
            reconcile_task_status_with_session_statuses(
                ah_rest_api_contract::TaskStatus::Completed,
                &[SessionStatus::Completed],
                None
            ),
            ah_rest_api_contract::TaskStatus::Completed
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn loop_state_is_live_only_while_the_driver_still_owns_the_task() {
        // One rule, read by both layers that can end a task: the REST status
        // projection and the executor's per-session reconcile, which writes
        // `tasks.status`. Between two phases every session the driver has
        // started is terminal and the next does not exist yet, so neither layer
        // may read that shape as an outcome while this says the driver is live.
        fn metadata_for(phase: Option<&str>) -> LoopStateMetadata {
            LoopStateMetadata {
                phase: phase.map(ToOwned::to_owned),
                ..LoopStateMetadata::default()
            }
        }

        assert!(metadata_for(Some("supervision")).is_live());
        assert!(metadata_for(Some("implementation")).is_live());
        assert!(metadata_for(Some("review")).is_live());

        for terminal in ["completed", "failed", "cancelled", "stopped"] {
            assert!(
                !metadata_for(Some(terminal)).is_live(),
                "a {terminal} loop no longer owns its task"
            );
        }

        assert!(
            !metadata_for(None).is_live(),
            "a task with no loop driver is decided by its sessions, as before"
        );
        assert!(!LoopStateMetadata::default().is_live());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_status_stays_running_when_a_live_loop_is_between_phases() {
        // Regression: `scenario_neovim_feedback_delayed` /
        // `scenario_emacs_feedback_delayed` observed `GET /tasks` reporting
        // `completed` while the loop driver's supervisor session was blocked on
        // a pending feedback request. The driver's own record said
        // `phase: "supervision"`, `endedAt: null` and still named an active
        // session, so the task was demonstrably mid-flight; the terminal answer
        // came from projecting "every bound session is completed" onto the task
        // in the window between two phases.
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-10-07T11-35-24Z_editor-m2-delayed-feedback");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "PLANNING",
                "iteration": 0,
                "phase": "supervision",
                "activeSessionId": "session-supervisor",
                "endedAt": null,
                "sessionIds": ["session-implementation", "session-supervisor"]
            })
            .to_string(),
        )
        .expect("loop-state file");

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "Editor M2 manager kickoff: delayed feedback request".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let mut response = task_response_from_parts(task, 2, Vec::new());
        assert_eq!(response.phase.as_deref(), Some("supervision"));
        let session_statuses_by_id = BTreeMap::from([
            (
                "session-implementation".to_string(),
                SessionStatus::Completed,
            ),
            ("session-supervisor".to_string(), SessionStatus::Completed),
        ]);
        let session_statuses = session_statuses_by_id.values().cloned().collect::<Vec<_>>();
        response.status = reconcile_task_status_with_session_statuses(
            response.status,
            &session_statuses,
            response.phase.as_deref(),
        );
        reconcile_task_loop_state_with_session_statuses(&mut response, &session_statuses_by_id);
        response.status =
            reconcile_task_status_with_loop_phase(response.status, response.phase.as_deref());

        assert_eq!(
            response.status,
            ah_rest_api_contract::TaskStatus::Running,
            "GET /tasks must not report completed while the loop driver's phase is still running"
        );
        assert_eq!(response.phase.as_deref(), Some("supervision"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_without_a_loop_phase_still_completes_from_its_sessions() {
        // The guard above must stay scoped to live loops: a plain task carries
        // no loop phase, and its sessions finishing is the only signal that it
        // is done.
        assert_eq!(
            reconcile_task_status_with_session_statuses(
                ah_rest_api_contract::TaskStatus::Running,
                &[SessionStatus::Completed],
                None
            ),
            ah_rest_api_contract::TaskStatus::Completed
        );
        assert_eq!(
            reconcile_task_status_with_session_statuses(
                ah_rest_api_contract::TaskStatus::Running,
                &[SessionStatus::Completed],
                Some("completed")
            ),
            ah_rest_api_contract::TaskStatus::Completed,
            "a loop that has reached its terminal phase completes like any other task"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn terminal_loop_state_stays_completed_with_stale_running_session() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-04T02-16-54Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "CUSTOM",
                "iteration": 0,
                "phase": "completed",
                "activeSessionId": null,
                "endedAt": "2026-07-04T02:16:54.788Z",
                "sessionIds": ["startup-session"]
            })
            .to_string(),
        )
        .expect("loop-state file");

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "completed".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let mut response = task_response_from_parts(task, 0, Vec::new());
        if !task_status_is_terminal(response.status) {
            response.status = reconcile_task_status_with_session_statuses(
                response.status,
                &[SessionStatus::Running],
                response.phase.as_deref(),
            );
        }
        let session_statuses_by_id =
            BTreeMap::from([("startup-session".to_string(), SessionStatus::Running)]);
        reconcile_task_loop_state_with_session_statuses(&mut response, &session_statuses_by_id);
        response.status =
            reconcile_task_status_with_loop_phase(response.status, response.phase.as_deref());

        assert_eq!(response.status, ah_rest_api_contract::TaskStatus::Completed);
        assert_eq!(response.phase.as_deref(), Some("completed"));
        assert_eq!(response.loop_state["phase"], "completed");
        assert_eq!(
            response.loop_state["activeSessionId"],
            serde_json::Value::Null
        );
        assert_eq!(response.loop_state["endedAt"], "2026-07-04T02:16:54.788Z");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn completed_loop_phase_wins_after_active_session_reconciliation() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-04T02-16-54Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "CUSTOM",
                "iteration": 0,
                "phase": "completed",
                "activeSessionId": null,
                "endedAt": "2026-07-04T02:16:54.788Z",
                "sessionIds": ["startup-session"]
            })
            .to_string(),
        )
        .expect("loop-state file");

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let mut response = task_response_from_parts(task, 0, Vec::new());
        response.status = reconcile_task_status_with_session_statuses(
            response.status,
            &[SessionStatus::Running],
            response.phase.as_deref(),
        );
        let session_statuses_by_id =
            BTreeMap::from([("startup-session".to_string(), SessionStatus::Running)]);
        reconcile_task_loop_state_with_session_statuses(&mut response, &session_statuses_by_id);
        response.status =
            reconcile_task_status_with_loop_phase(response.status, response.phase.as_deref());

        assert_eq!(response.phase.as_deref(), Some("completed"));
        assert_eq!(
            response.status,
            ah_rest_api_contract::TaskStatus::Completed,
            "a completed loop-state phase must not be overwritten by a stale active session row"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn latest_session_status_event_prefers_terminal_history_over_stale_row_status() {
        let log = TestLog::new("latest-session-status-event-terminal-history");
        let events = vec![
            SessionEvent::status(SessionStatus::Queued, 1_700_000_000_000),
            SessionEvent::status(SessionStatus::Running, 1_700_000_001_000),
            SessionEvent::log(
                SessionLogLevel::Info,
                "Review approved".to_string(),
                None,
                1_700_000_002_000,
            ),
            SessionEvent::status(SessionStatus::Completed, 1_700_000_003_000),
        ];

        assert_eq!(
            latest_session_status_event(&events),
            Some((SessionStatus::Completed, 1_700_000_003_000)),
            "/tasks/:id/sessions must not let stale persisted running rows make completed histories look active; log={}",
            log.path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_loop_state_clears_terminal_active_session_after_restart() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-05T01-55-14Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "CUSTOM",
                "iteration": 1,
                "phase": "implementation",
                "activeSessionId": "session-orphaned",
                "sessionIds": ["session-completed", "session-orphaned"]
            })
            .to_string(),
        )
        .expect("loop-state file");

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let mut response = task_response_from_parts(task, 2, Vec::new());
        let session_statuses_by_id = BTreeMap::from([
            ("session-completed".to_string(), SessionStatus::Completed),
            ("session-orphaned".to_string(), SessionStatus::Stopped),
        ]);
        reconcile_task_loop_state_with_session_statuses(&mut response, &session_statuses_by_id);

        assert_eq!(
            response.loop_state["activeSessionId"],
            serde_json::Value::Null,
            "GET /tasks/:id must not keep advertising a stopped child session as the loop's active session after server restart"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_status_projects_failed_when_running_loop_loses_all_sessions() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-05T05-25-55Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "CUSTOM",
                "iteration": 0,
                "phase": "implementation",
                "activeSessionId": null,
                "endedAt": null,
                "sessionIds": ["session-startup", "session-implementation"]
            })
            .to_string(),
        )
        .expect("loop-state file");

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            created_by_user_id: None,
        };

        let mut response = task_response_from_parts(task, 2, Vec::new());
        let session_statuses_by_id = BTreeMap::from([
            ("session-startup".to_string(), SessionStatus::Stopped),
            ("session-implementation".to_string(), SessionStatus::Stopped),
        ]);
        let session_statuses = session_statuses_by_id.values().cloned().collect::<Vec<_>>();
        response.status = reconcile_task_status_with_session_statuses(
            response.status,
            &session_statuses,
            response.phase.as_deref(),
        );
        reconcile_task_loop_state_with_session_statuses(&mut response, &session_statuses_by_id);

        assert_eq!(response.status, ah_rest_api_contract::TaskStatus::Failed);
        assert_eq!(response.phase.as_deref(), Some("implementation"));
        assert_eq!(
            response.loop_state["activeSessionId"],
            serde_json::Value::Null
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_response_uses_loop_state_mtime_for_updated_at_projection() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-05T01-55-14Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "CUSTOM",
                "iteration": 1,
                "phase": "implementation",
                "sessionIds": ["session-1"]
            })
            .to_string(),
        )
        .expect("loop-state file");

        let old_updated_at = "1970-01-01T00:00:00Z";
        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: old_updated_at.to_string(),
            updated_at: old_updated_at.to_string(),
            created_by_user_id: None,
        };

        let response = task_response_from_parts(task, 0, Vec::new());
        let projected = chrono::DateTime::parse_from_rfc3339(&response.updated_at)
            .expect("projected updated_at is RFC3339");
        let old = chrono::DateTime::parse_from_rfc3339(old_updated_at).expect("old timestamp");

        assert!(
            projected > old,
            "GET /tasks/:id updated_at should advance when loop-state.json changed after the task row; got {}",
            response.updated_at
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn projected_task_updated_at_uses_live_session_activity() {
        let _log = TestLog::new("projected-task-updated-at-uses-live-session-activity");
        let task_updated_at = "2026-07-05T19:14:03Z";
        let older_session_activity = chrono::DateTime::parse_from_rfc3339("2026-07-05T19:14:02Z")
            .expect("older activity timestamp")
            .with_timezone(&chrono::Utc);
        let newer_session_activity = chrono::DateTime::parse_from_rfc3339("2026-07-05T19:16:51Z")
            .expect("newer activity timestamp")
            .with_timezone(&chrono::Utc);

        let projected = projected_task_updated_at_from_candidates(
            task_updated_at,
            [older_session_activity, newer_session_activity],
        );

        assert_eq!(
            projected, "2026-07-05T19:16:51+00:00",
            "GET /tasks/:id updated_at should reflect live session log/event activity, not only task-row or loop-state writes"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_response_projects_failed_status_from_terminal_loop_phase() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-05T03-19-30Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "strategy": "CUSTOM",
                "iteration": 1,
                "phase": "failed",
                "activeSessionId": null,
                "endedAt": "2026-07-05T03:19:30.230Z",
                "sessionIds": ["session-completed", "session-stopped"]
            })
            .to_string(),
        )
        .expect("loop-state file");

        let task = ah_local_db::TaskRecord {
            id: TaskId("task-test".to_string()),
            prompt: "run issue-fixing campaign".to_string(),
            workspace_path: Some(temp.path().to_string_lossy().to_string()),
            status: "running".to_string(),
            created_at: "2026-07-05T01:55:13.826Z".to_string(),
            updated_at: "2026-07-05T01:55:13.827Z".to_string(),
            created_by_user_id: None,
        };

        let response = task_response_from_parts(task, 2, Vec::new());

        assert_eq!(response.status, ah_rest_api_contract::TaskStatus::Failed);
        assert_eq!(response.phase.as_deref(), Some("failed"));
        assert_eq!(response.loop_state["endedAt"], "2026-07-05T03:19:30.230Z");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn loop_state_session_ids_reads_dump_state_for_task_session_convergence() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-03T18-09-22Z_issue-fixing");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        std::fs::write(
            run_dir.join("loop-state.json"),
            serde_json::json!({
                "loopId": "loop-test",
                "sessionIds": ["session-direct", "", "session-child", "session-parent"]
            })
            .to_string(),
        )
        .expect("loop-state file");
        write_matching_task_config(&run_dir, "task-test", Some("session-parent"));

        assert_eq!(
            loop_state_session_ids(&temp.path().to_string_lossy(), "task-test", &[]),
            vec![
                "session-parent".to_string(),
                "session-direct".to_string(),
                "session-child".to_string()
            ],
            "/tasks/:id/sessions must share the same loop-state session source as task rows"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_session_response_role_uses_loop_state_parent_for_legacy_startup_anchor() {
        let labels = std::collections::HashMap::new();

        assert_eq!(
            task_session_response_role(&labels, "startup-session", Some("startup-session")),
            Some("startup".to_string()),
            "legacy startup anchor rows may predate sdk.role labels, but task-config parentSessionId still identifies them"
        );
        assert_eq!(
            task_session_response_role(&labels, "implementation-session", Some("startup-session")),
            None,
            "non-parent sessions without explicit labels should remain unclassified"
        );

        let mut labels = std::collections::HashMap::new();
        labels.insert("sdk.role".to_string(), "implementation".to_string());
        assert_eq!(
            task_session_response_role(&labels, "startup-session", Some("startup-session")),
            Some("implementation".to_string()),
            "explicit session labels must take precedence over loop-state fallback"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn startup_decision_log_message_projects_planning_manager_history() {
        let message = startup_decision_log_message(
            &serde_json::json!({
                "strategy": "PLANNING",
                "reasoning": "Auto-selected PLANNING for a multi-agent task"
            })
            .to_string(),
        )
        .expect("startup decision message");

        assert!(
            message.contains("implementation-review pipeline"),
            "PLANNING startup decisions should project the manager pipeline text: {message}"
        );
        assert!(
            message.contains("Auto-selected PLANNING"),
            "startup decision projection should preserve reasoning: {message}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn startup_decision_log_message_reads_dump_directory() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-03T20-05-22Z_editor-m2-manager-kickoff");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "task-test", None);
        std::fs::write(
            run_dir.join("startup-decision.json"),
            serde_json::json!({
                "strategy": "PLANNING",
                "reasoning": "deterministic startup decision"
            })
            .to_string(),
        )
        .expect("startup decision file");

        let message =
            read_startup_decision_log_message(&temp.path().to_string_lossy(), "task-test", &[])
                .expect("startup decision message from dump");

        assert!(
            message.contains("implementation-review pipeline"),
            "startup decision dumps should feed startup session history projection: {message}"
        );
        assert!(message.contains("deterministic startup decision"));
    }

    /// The loop driver's files are read from its folder in the workspace: what a
    /// link leads to is not used, and a pipe does not hold the reader.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn loop_state_files_are_read_without_links() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().expect("folder");
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).expect("folder");
        let files = [
            (
                "loop-state.json",
                r#"{"phase": "outside", "sessionIds": ["s-1"]}"#,
            ),
            (
                "task-config.json",
                r#"{"taskId": "task-test", "parentSessionId": "outside"}"#,
            ),
            (
                "startup-decision.json",
                r#"{"strategy": "PLANNING", "reasoning": "outside"}"#,
            ),
            (
                "feature-catalog.json",
                r#"[{"id": "F1", "name": "outside", "description": "", "category": "", "priority": "", "status": ""}]"#,
            ),
        ];
        for (name, content) in files {
            std::fs::write(outside.join(name), content).expect("file outside");
        }
        // What the four readers find, whichever file they fell back to.
        let found = |workspace: &std::path::Path| {
            let workspace = workspace.to_string_lossy();
            [
                read_loop_state_metadata(&workspace, "task-test", &[]).modified_at.is_some(),
                read_loop_state_parent_session_id(&workspace, "task-test", &[]).is_some(),
                read_startup_decision_log_message(&workspace, "task-test", &[]).is_some(),
                read_standard_loop_state_file(&workspace, "feature-catalog.json").is_some(),
            ]
        };
        let copy = |folder: &std::path::Path| {
            std::fs::create_dir_all(folder).expect("folder");
            for (name, _) in files {
                std::fs::copy(outside.join(name), folder.join(name)).expect("copy");
            }
        };
        let workspace = |name: &str| {
            let workspace = temp.path().join(name);
            std::fs::create_dir_all(workspace.join(".ah")).expect("workspace");
            workspace
        };

        let plain = workspace("plain");
        copy(&plain.join(".ah/loop-state"));
        assert_eq!(found(&plain), [true; 4], "control: files");
        let dump = workspace("dump");
        copy(&dump.join(".ah/loop-state/run-1"));
        assert_eq!(found(&dump), [true, true, true, false], "control: a dump");

        let linked = workspace("linked-files");
        for folder in ["", "run-1"] {
            let folder = linked.join(".ah/loop-state").join(folder);
            std::fs::create_dir_all(&folder).expect("folder");
            for (name, _) in files {
                symlink(outside.join(name), folder.join(name)).expect("link");
            }
        }
        assert_eq!(found(&linked), [false; 4], "links to files");
        // Only the dump's own file is a link.
        let config = linked.join(".ah/loop-state/run-1/task-config.json");
        std::fs::remove_file(&config).expect("remove");
        std::fs::copy(outside.join("task-config.json"), &config).expect("copy");
        assert_eq!(found(&linked), [false, true, false, false]);

        let inside = workspace("linked-inside");
        copy(&inside.join("kept"));
        std::fs::create_dir(inside.join(".ah/loop-state")).expect("folder");
        for (name, _) in files {
            symlink(
                std::path::Path::new("../../kept").join(name),
                inside.join(".ah/loop-state").join(name),
            )
            .expect("link");
        }
        assert_eq!(
            found(&inside),
            [false; 4],
            "links to files in the workspace"
        );

        let folder = workspace("linked-folder");
        symlink(&outside, folder.join(".ah/loop-state")).expect("link");
        assert_eq!(found(&folder), [false; 4], "a link to the folder");
        let dumps = workspace("linked-dump");
        std::fs::create_dir(dumps.join(".ah/loop-state")).expect("folder");
        symlink(&outside, dumps.join(".ah/loop-state/run-1")).expect("link");
        assert_eq!(found(&dumps), [false; 4], "a link to a dump");

        let pipes = workspace("pipes");
        std::fs::create_dir(pipes.join(".ah/loop-state")).expect("folder");
        for (name, _) in files {
            let path = pipes.join(".ah/loop-state").join(name);
            let made = std::process::Command::new("mkfifo").arg(&path).status();
            assert!(made.expect("mkfifo").success());
        }
        assert_eq!(found(&pipes), [false; 4], "pipes");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn startup_decision_log_message_ignores_unmatched_dump_directory() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let run_dir = temp
            .path()
            .join(".ah")
            .join("loop-state")
            .join("2026-07-04T02-16-54Z_editor-m2-manager-kickoff");
        std::fs::create_dir_all(&run_dir).expect("loop-state dump dir");
        write_matching_task_config(&run_dir, "other-task", Some("other-startup-session"));
        std::fs::write(
            run_dir.join("startup-decision.json"),
            serde_json::json!({
                "strategy": "CUSTOM",
                "reasoning": "stale decision from another task"
            })
            .to_string(),
        )
        .expect("startup decision file");

        assert!(
            read_startup_decision_log_message(&temp.path().to_string_lossy(), "task-test", &[])
                .is_none(),
            "startup session history must not project stale startup decisions from another task"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_context_files_deserializes_from_json() {
        let json = serde_json::json!({
            "prompt": "Fix the login bug",
            "repo": { "mode": "none" },
            "runtime": { "type": "disabled" },
            "agents": [{ "type": "claude-code", "version": "latest", "settings": { "model": "sonnet" } }],
            "output": { "format": "text", "flavor": "native" },
            "contextFiles": ["specs/Auth.md", "specs/Login.md"]
        });

        let request: CreateTaskRequest = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(
            request.context_files,
            Some(vec![
                "specs/Auth.md".to_string(),
                "specs/Login.md".to_string()
            ])
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_context_files_none_when_absent() {
        let json = serde_json::json!({
            "prompt": "Fix the login bug",
            "repo": { "mode": "none" },
            "runtime": { "type": "disabled" },
            "agents": [{ "type": "claude-code", "version": "latest", "settings": { "model": "sonnet" } }],
            "output": { "format": "text", "flavor": "native" }
        });

        let request: CreateTaskRequest = serde_json::from_value(json).expect("should deserialize");
        assert_eq!(request.context_files, None);
    }

    /// A named file is read in the workspace, through a link only to a place in
    /// it.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_context_snippet_comes_from_the_workspace() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().expect("folder");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(workspace.join("docs")).expect("workspace");
        std::fs::write(workspace.join("docs/a.md"), "in the workspace").expect("file");
        symlink("docs/a.md", workspace.join("link.md")).expect("link");
        let pipe = workspace.join("pipe.md");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.expect("mkfifo").success());
        let snippet = |name: &str| {
            merge_context_files(&[name.to_string()], &[], &workspace)
                .map(|results| results[0].snippet.clone())
        };
        for name in ["docs/a.md", "./docs/a.md", "link.md"] {
            assert_eq!(
                snippet(name).expect("snippet"),
                "in the workspace",
                "{name}"
            );
        }
        for name in ["pipe.md", "none.md", "docs"] {
            assert_eq!(
                snippet(name).expect("snippet"),
                "(file not readable)",
                "{name}"
            );
        }
        std::fs::write(temp.path().join("outside.md"), "outside").expect("file");
        symlink(temp.path().join("outside.md"), workspace.join("out.md")).expect("link");
        assert!(snippet("out.md").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_merge_context_files_prepends_and_deduplicates() {
        // Create a temp dir so path validation passes
        let tmp = std::env::temp_dir().join("ah_test_merge_ctx");
        let _ = std::fs::create_dir_all(&tmp);

        // Create a test file so read works
        let spec_dir = tmp.join("specs");
        let _ = std::fs::create_dir_all(&spec_dir);
        std::fs::write(spec_dir.join("Auth.md"), "# Auth spec content").unwrap();
        std::fs::write(spec_dir.join("Other.md"), "# Other spec content").unwrap();

        // Simulate existing semantic results
        let existing = vec![
            RankedResult {
                document: DocumentMeta {
                    id: "specs/Auth.md".to_string(),
                    source_path: "specs/Auth.md".to_string(),
                    doc_type: DocType::Spec,
                    title: "Auth".to_string(),
                    last_modified: String::new(),
                    tags: vec![],
                },
                score: 0.8,
                snippet: "Auth snippet".to_string(),
                match_type: MatchType::Semantic,
                section: None,
            },
            RankedResult {
                document: DocumentMeta {
                    id: "specs/Other.md".to_string(),
                    source_path: "specs/Other.md".to_string(),
                    doc_type: DocType::Spec,
                    title: "Other".to_string(),
                    last_modified: String::new(),
                    tags: vec![],
                },
                score: 0.6,
                snippet: "Other snippet".to_string(),
                match_type: MatchType::Semantic,
                section: None,
            },
        ];

        // Client provides Auth.md (duplicate) and a new file
        let context_files = vec!["specs/Auth.md".to_string()];

        let merged = merge_context_files(&context_files, &existing, &tmp).unwrap();

        // Should have 2 results: client Auth.md (score 1.0) + auto Other.md (score 0.6)
        assert_eq!(merged.len(), 2);

        // First result is the client-provided one with score 1.0
        assert_eq!(merged[0].document.source_path, "specs/Auth.md");
        assert_eq!(merged[0].score, 1.0);
        assert_eq!(merged[0].match_type, MatchType::Keyword);

        // Second result is the non-duplicate auto result
        assert_eq!(merged[1].document.source_path, "specs/Other.md");
        assert_eq!(merged[1].score, 0.6);

        // Cleanup
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_context_file_path_rejects_traversal() {
        let tmp = std::env::temp_dir().join("ah_test_validate_ctx");
        let _ = std::fs::create_dir_all(&tmp);

        assert!(validate_context_file_path("../etc/passwd", &tmp).is_err());
        assert!(validate_context_file_path("/etc/passwd", &tmp).is_err());
        assert!(validate_context_file_path("specs/../../../etc/passwd", &tmp).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_task_callback_port_falls_back_to_bound_server_port() {
        assert_eq!(
            rest_server_port_from_sources(None, 52123, None),
            Some(52123)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_task_callback_port_prefers_state_then_env_then_bind_port() {
        assert_eq!(
            rest_server_port_from_sources(Some(4100), 52123, Some(4200)),
            Some(4100)
        );
        assert_eq!(
            rest_server_port_from_sources(None, 52123, Some(4200)),
            Some(4200)
        );
        assert_eq!(rest_server_port_from_sources(None, 0, None), None);
    }

    /// WA3 fail-open regression, through the real `POST /api/v1/tasks`
    /// handler (`specs/Workspace-Repositories.md` § "Server-side preparation
    /// under the admitted contract"): every session the handler creates names
    /// its task in its FIRST durable row, and still does at the instant its
    /// launch parameters make it runnable. An executor may claim a session
    /// from that instant on; one claimed before its task was known would
    /// launch without the task's execution contract (no grant re-check, no
    /// prepared workspace).
    ///
    /// Observed by the database itself, not by a stand-in store: two SQLite
    /// triggers, added to the server's real (in-memory) database before the
    /// server starts, copy each `sessions` row's `task_id` as it is INSERTED,
    /// and again as each `task_launch_params` row is inserted. Both fire inside
    /// the writing transaction, so they record exactly what that write made
    /// durable, whatever a later write changes. No mocks: the real server
    /// (`RestHarness`), handler, session store and database. The harness's
    /// stand-in task controller serves only pause/resume/stop, which this
    /// test does not call, and the harness runs no executor, so nothing but
    /// the handler writes these rows.
    ///
    /// Falsifying mutation: switching the handler back to
    /// `create_session_for_team` followed by `associate_session_with_task`
    /// inserts the row (and its launch parameters) without the task, which
    /// the association only adds afterwards, and turns this test red.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn post_tasks_binds_each_session_to_its_task_from_its_first_durable_row()
    -> anyhow::Result<()> {
        use crate::test_harness::rest_harness::RestHarness;
        let mut log = TestLog::new("task-handler-first-row");
        let db = Arc::new(ah_local_db::Database::open_in_memory().await?);
        for statement in [
            "CREATE TABLE wa3_first_session_rows (session_id TEXT PRIMARY KEY, task_id TEXT, \
             task_id_when_runnable TEXT, runnable INTEGER NOT NULL DEFAULT 0)",
            "CREATE TRIGGER wa3_first_session_row AFTER INSERT ON sessions BEGIN \
             INSERT INTO wa3_first_session_rows (session_id, task_id) VALUES (NEW.id, NEW.task_id); \
             END",
            "CREATE TRIGGER wa3_session_runnable AFTER INSERT ON task_launch_params BEGIN \
             UPDATE wa3_first_session_rows SET runnable = 1, task_id_when_runnable = \
             (SELECT task_id FROM sessions WHERE id = NEW.session_id) \
             WHERE session_id = NEW.session_id; END",
        ] {
            sqlx::query(statement).execute(db.pool()).await?;
        }
        let controller: Arc<dyn crate::dependencies::TaskController> =
            Arc::new(crate::test_harness::test_controller::TestTaskController::new());
        let config = crate::config::ServerConfig {
            bind_addr: "127.0.0.1:0".parse()?,
            api_key: None,
            enable_cors: true,
            acp: crate::config::AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse()?,
                ..crate::config::AcpConfig::default()
            },
            ..crate::config::ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config_and_database(controller, config, Arc::clone(&db)).await;
        let mut request = RestHarness::sample_task_request();
        request.agents[0].count = 2;
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/tasks", harness.rest_url))
            .json(&request)
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        writeln!(log.file, "POST /api/v1/tasks -> {status} {body}")?;
        assert_eq!(status, reqwest::StatusCode::CREATED, "{body}");
        let created: ah_rest_api_contract::CreateTaskResponse = serde_json::from_str(&body)?;
        assert_eq!(created.session_ids.len(), 2, "{body}");

        for session_id in &created.session_ids {
            let row: Option<(Option<String>, Option<String>, i64)> = sqlx::query_as(
                "SELECT task_id, task_id_when_runnable, runnable FROM wa3_first_session_rows \
                 WHERE session_id = ?",
            )
            .bind(session_id)
            .fetch_optional(db.pool())
            .await?;
            writeln!(log.file, "{session_id}: {row:?}")?;
            let (first, when_runnable, runnable) =
                row.unwrap_or_else(|| panic!("vacuity: no row was inserted for {session_id}"));
            assert_eq!(
                runnable, 1,
                "vacuity: {session_id} was made runnable through its launch parameters"
            );
            assert_eq!(
                first.as_deref(),
                Some(created.task_id.as_str()),
                "{session_id}'s first durable row must name its task"
            );
            assert_eq!(
                when_runnable.as_deref(),
                Some(created.task_id.as_str()),
                "{session_id} must name its task when it becomes runnable"
            );
        }
        Ok(())
    }

    /// The production daemon (`DefaultServerDependencies`, its executor
    /// included) over an in-memory database, serving its real HTTP router on
    /// a loopback port, its session store keeping one-off keys in
    /// `credentials`. Returns the base URL, the daemon's state, and what to
    /// abort when the test ends.
    #[cfg(target_os = "linux")] // only the Linux-only locked-vault tests use it
    async fn serve_daemon_with_session_credentials(
        credentials: crate::session_credentials::SharedSessionCredentials,
    ) -> anyhow::Result<(String, AppState, Vec<tokio::task::AbortHandle>)> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let config = crate::config::ServerConfig {
            bind_addr: addr,
            session_credentials: Some(credentials),
            acp: crate::config::AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse()?,
                ..crate::config::AcpConfig::default()
            },
            ..crate::config::ServerConfig::default()
        };
        let (state, mut aborts) =
            crate::dependencies::DefaultServerDependencies::new(config.clone())
                .await?
                .into_state_with_abort_handles();
        let server = crate::server::Server::with_state(config, state.clone()).await?;
        let server = server.bind_with_listener(listener).await?;
        aborts.push(
            tokio::spawn(async move {
                let _ = server.serve().await;
            })
            .abort_handle(),
        );
        let base_url = format!("http://{addr}");
        let client = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let healthy = client
                .get(format!("{base_url}/api/v1/healthz"))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success());
            if healthy {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the daemon never became healthy"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Ok((base_url, state, aborts))
    }

    /// A vault in a fresh directory, created with `pass` and locked.
    #[cfg(target_os = "linux")] // only the Linux-only locked-vault tests use it
    fn one_off_key_vault(pass: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = ah_vault::Vault::open(dir.path());
        vault.create(pass).expect("create the vault");
        vault.lock();
        dir
    }

    /// A task that names no repository and no working directory, so its
    /// creation would give it a scratch workspace, with a one-off provider
    /// key and `count` sessions of one agent.
    #[cfg(target_os = "linux")] // only the Linux-only locked-vault tests use it
    fn one_off_key_task(key: &str, count: usize) -> serde_json::Value {
        serde_json::json!({
            "prompt": "a task with its own provider key",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "agents": [{
                "agent": { "software": "claude", "version": "latest" },
                "model": "",
                "count": count,
            }],
            "output": { "format": "text", "flavor": "native" },
            "llmProvider": { "baseUrl": "http://127.0.0.1:9/v1", "apiKey": key },
        })
    }

    /// What a refused creation must not leave in the daemon's database.
    #[cfg(target_os = "linux")] // only the Linux-only locked-vault tests use it
    async fn rows_of(state: &AppState, table: &str) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(state.db.pool())
                .await?,
        )
    }

    /// The entries of the scratch workspaces root.
    #[cfg(target_os = "linux")] // only the Linux-only locked-vault tests use it
    fn scratch_entries(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        match std::fs::read_dir(root) {
            Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Agent Session Supervision §3.1 rule 3 and `specs/REST-Service/API.md`
    /// § "Create Task / Session: a one-off provider key" (manager decision
    /// 2026-12-10): over REST, a task whose one-off provider key cannot be
    /// held because the vault is locked is answered `423 Locked`, a
    /// problem document (`application/problem+json`) with the code
    /// `vault-locked` and the unlock message, free of the key; and the vault
    /// is checked before the task row is written, so nothing of the task
    /// exists afterwards: no task row, execution contract, session,
    /// obligation, scratch workspace, launcher process or vault entry.
    ///
    /// No mocks: the production daemon and its executor, its HTTP router and
    /// handler, a real vault in a temporary directory opened with the wrong
    /// passphrase (as `supervised_launch`'s locked-vault test does), and the
    /// real database. The task names no repository, so a creation that got
    /// past the check would make its scratch workspace under the root this
    /// test points `AH_SCRATCH_WORKSPACES_DIR` at.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    async fn test_session_supervision_rest_locked_vault_answers_423_before_the_task_exists()
    -> anyhow::Result<()> {
        const KEY: &str = "sk-rest-one-off-6d0b21e4a9";
        let mut log = TestLog::new("rest-locked-vault-423");
        let _env = crate::test_env::EnvSnapshot::take();
        let scratch = tempfile::tempdir()?;
        std::env::set_var(
            ah_core::scratch_workspace::SCRATCH_WORKSPACES_DIR_ENV,
            scratch.path(),
        );
        assert_eq!(
            ah_core::scratch_workspace::scratch_workspaces_root(),
            scratch.path(),
            "vacuity guard: a scratch workspace would be made where this test looks"
        );
        let vault_dir = one_off_key_vault("the-vault-pass");
        let locked: crate::session_credentials::SharedSessionCredentials =
            Arc::new(crate::session_credentials::VaultSessionCredentials::new(
                vault_dir.path().to_path_buf(),
                Some("not-the-vault-pass".to_string()),
            ));
        let (base_url, state, aborts) =
            serve_daemon_with_session_credentials(locked.clone()).await?;

        let response = reqwest::Client::new()
            .post(format!("{base_url}/api/v1/tasks"))
            .json(&one_off_key_task(KEY, 1))
            .send()
            .await?;
        let status = response.status();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let text = response.text().await?;
        writeln!(
            log.file,
            "POST /api/v1/tasks -> {status} {content_type} {text}"
        )?;
        assert_eq!(status, reqwest::StatusCode::LOCKED, "{text}");
        assert_eq!(content_type, "application/problem+json", "{text}");
        let body: serde_json::Value = serde_json::from_str(&text)?;
        assert_eq!(body["code"], "vault-locked", "{text}");
        assert_eq!(body["status"], 423, "{text}");
        assert_eq!(
            body["type"], "https://docs.agent-harbor.com/errors/vault-locked",
            "{text}"
        );
        assert_eq!(body["title"], "Vault locked", "{text}");
        let detail = body["detail"].as_str().unwrap_or_default();
        assert!(
            detail.contains("the vault is locked") && detail.contains("unlock the vault"),
            "the body carries the unlock message: {text}"
        );
        assert!(!text.contains(KEY), "the refusal holds no secret: {text}");

        let effects = state.side_effects.snapshot();
        let sessions = state.session_store.list_sessions(&Default::default()).await?;
        // The executor's own poll finds nothing to launch.
        let counts = (
            rows_of(&state, "tasks").await?,
            rows_of(&state, "execution_contracts").await?,
            rows_of(&state, "sessions").await?,
            rows_of(&state, "task_launch_params").await?,
            rows_of(&state, "session_obligations").await?,
        );
        for aborted in aborts {
            aborted.abort();
        }
        writeln!(log.file, "rows {counts:?} effects {effects:?}")?;
        assert_eq!(
            counts,
            (0, 0, 0, 0, 0),
            "(tasks, execution_contracts, sessions, task_launch_params, session_obligations)"
        );
        assert!(sessions.is_empty(), "no session: {sessions:?}");
        assert_eq!(effects.task_creations, 0, "no task was created");
        assert_eq!(
            effects.script_executions, 0,
            "no launcher process was started"
        );
        assert_eq!(
            scratch_entries(scratch.path()),
            Vec::<std::path::PathBuf>::new(),
            "no workspace was made"
        );
        assert_eq!(
            locked.held_sessions().map_err(anyhow::Error::msg)?,
            Vec::<String>::new(),
            "no vault entry"
        );
        Ok(())
    }

    /// A vault that unlocks for the creation's check and for the first seal,
    /// and is locked for every seal after it: the vault locking between the
    /// check and the seals (the check-then-seal race of §3.1 rule 3). Both
    /// halves are real vaults: one opened with its passphrase, the other the
    /// same vault opened with a wrong one. A double rather than a real lock
    /// because nothing else can place the lock at that instant.
    #[cfg(target_os = "linux")] // only the Linux-only locked-vault tests use it
    #[derive(Debug)]
    struct LocksAfterTheFirstSeal {
        unlocked: crate::session_credentials::VaultSessionCredentials,
        locked: crate::session_credentials::VaultSessionCredentials,
        seals: std::sync::atomic::AtomicUsize,
    }

    #[cfg(target_os = "linux")] // only the Linux-only locked-vault tests use it
    impl crate::session_credentials::SessionCredentials for LocksAfterTheFirstSeal {
        fn store(
            &self,
            session_id: &str,
            secret: &str,
        ) -> Result<(), crate::session_credentials::StoreFailure> {
            if self.seals.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                self.unlocked.store(session_id, secret)
            } else {
                self.locked.store(session_id, secret)
            }
        }
        fn load(&self, session_id: &str) -> Result<zeroize::Zeroizing<String>, String> {
            self.unlocked.load(session_id)
        }
        fn remove(&self, session_id: &str) -> Result<bool, String> {
            self.unlocked.remove(session_id)
        }
        fn held_sessions(&self) -> Result<Vec<String>, String> {
            self.unlocked.held_sessions()
        }
        fn check_unlocks(&self) -> Result<(), crate::session_credentials::StoreFailure> {
            self.unlocked.check_unlocks()
        }
    }

    /// §3.1 rule 3, the check-then-seal race: when the vault locks after the
    /// creation checked it, the seal still refuses, over REST as the check
    /// does (`423`, `vault-locked`), and the refusal still leaves nothing: the
    /// store seals every session's key before it creates any session, so a
    /// task of two sessions whose second seal is refused has no session, and
    /// the task row and scratch workspace written after the check are taken
    /// back. The first session's sealed entry is removed too.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(env)]
    async fn test_session_supervision_rest_a_vault_locked_after_the_check_leaves_nothing()
    -> anyhow::Result<()> {
        const KEY: &str = "sk-rest-one-off-race-81c4f0d2";
        const PASS: &str = "the-vault-pass";
        let mut log = TestLog::new("rest-vault-locked-after-check");
        let _env = crate::test_env::EnvSnapshot::take();
        let scratch = tempfile::tempdir()?;
        std::env::set_var(
            ah_core::scratch_workspace::SCRATCH_WORKSPACES_DIR_ENV,
            scratch.path(),
        );
        let vault_dir = one_off_key_vault(PASS);
        let racing = Arc::new(LocksAfterTheFirstSeal {
            unlocked: crate::session_credentials::VaultSessionCredentials::new(
                vault_dir.path().to_path_buf(),
                Some(PASS.to_string()),
            ),
            locked: crate::session_credentials::VaultSessionCredentials::new(
                vault_dir.path().to_path_buf(),
                Some("not-the-vault-pass".to_string()),
            ),
            seals: Default::default(),
        });
        let (base_url, state, aborts) =
            serve_daemon_with_session_credentials(racing.clone()).await?;

        let response = reqwest::Client::new()
            .post(format!("{base_url}/api/v1/tasks"))
            .json(&one_off_key_task(KEY, 2))
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await?;
        writeln!(log.file, "POST /api/v1/tasks -> {status} {text}")?;
        let seals = racing.seals.load(std::sync::atomic::Ordering::SeqCst);
        let effects = state.side_effects.snapshot();
        let counts = (
            rows_of(&state, "tasks").await?,
            rows_of(&state, "sessions").await?,
            rows_of(&state, "task_launch_params").await?,
            rows_of(&state, "session_obligations").await?,
        );
        let sessions = state.session_store.list_sessions(&Default::default()).await?;
        for aborted in aborts {
            aborted.abort();
        }
        writeln!(
            log.file,
            "seals {seals} rows {counts:?} effects {effects:?}"
        )?;
        assert_eq!(
            seals, 2,
            "vacuity guard: the first seal succeeded, the second was refused"
        );
        assert_eq!(
            effects.task_creations, 1,
            "vacuity guard: the task row was written before the refused seal"
        );
        assert_eq!(status, reqwest::StatusCode::LOCKED, "{text}");
        let body: serde_json::Value = serde_json::from_str(&text)?;
        assert_eq!(body["code"], "vault-locked", "{text}");
        assert!(!text.contains(KEY), "the refusal holds no secret: {text}");
        assert_eq!(
            counts,
            (0, 0, 0, 0),
            "(tasks, sessions, task_launch_params, session_obligations)"
        );
        assert!(sessions.is_empty(), "no session: {sessions:?}");
        assert_eq!(
            effects.script_executions, 0,
            "no launcher process was started"
        );
        assert_eq!(
            scratch_entries(scratch.path()),
            Vec::<std::path::PathBuf>::new(),
            "the scratch workspace was taken back"
        );
        use crate::session_credentials::SessionCredentials as _;
        assert_eq!(
            racing.held_sessions().map_err(anyhow::Error::msg)?,
            Vec::<String>::new(),
            "the first session's sealed entry was removed"
        );
        Ok(())
    }
}
