// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-facing TaskOrchestrationSDK REST subset.

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::models::InternalSession;
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use ah_core::communication::{ChannelMessage, MessageId, Urgency};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{TaskId, TaskLaunchParamsRecord, TaskStore, TeamId, TenantContext};
use ah_rest_api_contract::{
    FilterQuery, RuntimeConfig, RuntimeType, Session, SessionLinks, SessionStatus, TaskInfo,
    TaskSessionInfo, VcsInfo, WorkspaceInfo,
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
use std::io::Write as _;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use tokio::sync::Mutex as AsyncMutex;

const SDK_VERSION: &str = "1.0";
const MEMORY_FILE_LIMIT_BYTES: u64 = 1024 * 1024;
const MEMORY_WORKSPACE_LIMIT_BYTES: u64 = 50 * 1024 * 1024;
static LOOP_STATE_LOCKS: OnceLock<StdMutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> =
    OnceLock::new();

const SDK_CAPABILITIES: &[&str] = &[
    "spawnSession",
    "pauseSession",
    "resumeSession",
    "stopSession",
    "cancelSession",
    "branchSession",
    "subscribeEvents",
    "readTask",
    "readTaskSessions",
    "readMilestones",
    "appendMilestoneEntry",
    "readLoopState",
    "writeLoopState",
    "contextFiles",
    "feedback",
    "memory",
    "channels.notify",
    "ask",
];

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkCapabilitiesResponse {
    version: &'static str,
    task_id: String,
    capabilities: &'static [&'static str],
}

/// How a caller names the agent a sub-session should run.
///
/// A NAME is accepted beside the full choice because that is all a loop has.
/// `ah implement --agent codex` knows one word, and requiring it to assemble a
/// version, a model, a display name and a settings map to pass that word on is
/// what made the field unused in practice — every phase silently ran the
/// default agent whatever the operator asked for.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SubSessionAgent {
    Name(String),
    Choice(Box<AgentChoice>),
}

impl SubSessionAgent {
    /// The full choice this names, or `None` when the name is not a supported
    /// agent — which is a request error rather than a silent fallback to the
    /// default, since a caller that asked for `codex` and got Claude has been
    /// answered by something it did not ask for.
    ///
    /// `base` supplies everything a bare NAME cannot: the version, the model
    /// and the settings map. It is the deployment's own default rather than a
    /// constant, because a name-only sub-session that inherited a hardcoded
    /// `sonnet` would launch `gemini --model sonnet` — an agent the operator
    /// asked for, running a model from a different vendor.
    fn resolve(&self, base: &AgentChoice) -> Option<AgentChoice> {
        match self {
            Self::Choice(choice) => Some((**choice).clone()),
            Self::Name(name) => {
                let software = AgentSoftware::from_str_flexible(name)?;
                let mut choice = base.clone();
                choice.agent.software = software;
                choice.display_name = Some(name.clone());
                Some(choice)
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnSubSessionRequest {
    role: String,
    prompt: String,
    #[serde(default)]
    agent: Option<SubSessionAgent>,
    #[serde(default)]
    parent_session_ids: Vec<String>,
    #[serde(default)]
    continues_from: Option<String>,
    #[serde(default)]
    compaction_prompt: Option<String>,
    #[serde(default)]
    labels: HashMap<String, String>,
    #[serde(default)]
    metadata: Value,
    #[serde(default)]
    timeout_minutes: Option<u64>,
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
    Extension(sdk): Extension<SdkAuthContext>,
) -> ServerResult<Json<SdkCapabilitiesResponse>> {
    Ok(Json(SdkCapabilitiesResponse {
        version: SDK_VERSION,
        task_id: sdk.task_id,
        capabilities: SDK_CAPABILITIES,
    }))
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
    validate_sub_session_role(&request.role)?;
    if request.prompt.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "sub-session prompt cannot be empty".to_string(),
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

    let existing = task_sessions(&state, &tenant_ctx, &task_id).await?;
    let template = existing.first();
    let session_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let workspace_path = task
        .workspace_path
        .clone()
        .or_else(|| template.map(|session| session.workspace.mount_path.clone()))
        .unwrap_or_else(|| ".".to_string());

    let mut labels = request.labels;
    labels.insert("sdk.role".to_string(), request.role.clone());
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

    let prompt = request
        .compaction_prompt
        .as_ref()
        .map(|compaction| format!("{compaction}\n\n{}", request.prompt))
        .unwrap_or_else(|| request.prompt.clone());
    let fallback_agent = configured_default_agent(&state.config.execution);
    let agent = match request.agent.as_ref() {
        Some(named) => named.resolve(&fallback_agent).ok_or_else(|| {
            ServerError::BadRequest(format!(
                "sub-session names an unknown agent: {}",
                match named {
                    SubSessionAgent::Name(name) => name.clone(),
                    SubSessionAgent::Choice(choice) => choice.agent.software.to_string(),
                }
            ))
        })?,
        None => match template {
            Some(session) => session.agent.clone(),
            // Nothing named an agent — not the loop, not the task. This is the
            // silent substitution `assert_only_the_named_agent_spoke` exists to
            // catch, so it is at least recorded where an operator can find it.
            None => {
                tracing::warn!(
                    task_id = %task_id,
                    role = %request.role,
                    agent = %fallback_agent.agent.software,
                    "sub-session names no agent and its task has no session to \
                     inherit one from; running the deployment default"
                );
                fallback_agent.clone()
            }
        },
    };

    let session = Session {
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
        agentfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{session_id}"),
            events: format!("/api/v1/sessions/{session_id}/events"),
            logs: format!("/api/v1/sessions/{session_id}/logs"),
        },
    };

    let launch_params = TaskLaunchParamsRecord {
        id: 0,
        session_id: session_id.clone(),
        prompt: prompt.clone(),
        repo_url: session.vcs.repo_url.clone(),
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

    let internal = InternalSession {
        session: session.clone(),
        logs: Vec::new(),
        events: vec![ah_rest_api_contract::SessionEvent::status(
            SessionStatus::Queued,
            now.timestamp_millis() as u64,
        )],
        observed_timeline: None,
        fleet_assignment: None,
    };
    state
        .session_store
        .insert_session_for_team(
            internal,
            Some(task_id.clone()),
            Some(launch_params),
            owning_team.as_ref(),
        )
        .await
        .map_err(|err| ServerError::Internal(format!("failed to create sub-session: {err}")))?;

    for parent_session_id in &request.parent_session_ids {
        state
            .session_store
            .register_parent_session(&session_id, parent_session_id)
            .await
            .map_err(|err| {
                ServerError::Internal(format!(
                    "failed to register sub-session parent fan-out: {err}"
                ))
            })?;
    }

    Ok((
        StatusCode::CREATED,
        Json(TaskSessionInfo {
            id: session_id,
            task_id: Some(task_id),
            agent: Some(session.agent.agent.software.to_string()),
            role: Some(request.role),
            iteration: None,
            status: session.status.to_string(),
            started_at: String::new(),
            ended_at: None,
            parent_session_ids: session.parent_session_ids,
            continues_from: session.continues_from,
            forked_from: None,
            agentfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            prompt: Some(prompt),
            labels: session.task.labels,
        }),
    ))
}

pub async fn read_loop_state(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(sdk): Extension<SdkAuthContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Response> {
    ensure_sdk_task(&sdk, &task_id)?;
    let path = loop_state_path(&state, &tenant_ctx, &task_id).await?;
    let (state_json, etag) = read_loop_state_file(&path).await?;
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
    let path = loop_state_path(&state, &tenant_ctx, &task_id).await?;
    let lock = loop_state_lock(&path)?;
    let _guard = lock.lock().await;
    let (_, current_etag) = read_loop_state_file(&path).await?;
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
    write_atomic(&path, &bytes)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to write loop-state: {err}")))?;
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
    let workspace = task_workspace(&task, &task_id)?;
    let entry = format_milestone_entry(&request)?;
    let appended_bytes = entry.len();

    // Discovering the milestone file (a recursive directory walk + reads) and
    // inserting the entry (read + atomic rewrite) is multi-step blocking fs
    // I/O. Run it on a blocking thread so the async worker is not stalled.
    let milestone_id = request.milestone_id.clone();
    let walk_workspace = workspace.clone();
    let relative_file = tokio::task::spawn_blocking(move || {
        let file = find_milestone_file(&walk_workspace, &milestone_id)?;
        insert_milestone_entry(&file, &milestone_id, &entry)?;
        Ok::<_, ServerError>(
            file.strip_prefix(&walk_workspace)
                .unwrap_or(&file)
                .to_string_lossy()
                .to_string(),
        )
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
    let path = memory_file_path(&state, &tenant_ctx, &task_id, &filename).await?;
    let content = tokio::fs::read_to_string(&path).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ServerError::NotFound(format!("memory file '{filename}' not found"))
        } else {
            ServerError::Internal(format!("failed to read memory file: {err}"))
        }
    })?;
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
    let path = memory_file_path(&state, &tenant_ctx, &task_id, &filename).await?;
    enforce_memory_size(&path, request.content.as_bytes()).await?;
    write_atomic(&path, request.content.as_bytes())
        .await
        .map_err(|err| ServerError::Internal(format!("failed to write memory file: {err}")))?;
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
    let path = memory_file_path(&state, &tenant_ctx, &task_id, &filename).await?;
    let mut bytes = tokio::fs::read(&path).await.unwrap_or_default();
    bytes.extend_from_slice(request.entry.as_bytes());
    enforce_memory_size(&path, &bytes).await?;
    write_atomic(&path, &bytes)
        .await
        .map_err(|err| ServerError::Internal(format!("failed to append memory file: {err}")))?;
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
    let memory_dir = memory_dir(&state, &tenant_ctx, &task_id).await?;
    let query = request.query.to_lowercase();
    let query_len = request.query.len();

    // Scanning the memory directory and reading every file is multi-step
    // blocking fs I/O. Run it on a blocking thread so the async worker is not
    // stalled.
    let mut results = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        let entries = match std::fs::read_dir(&memory_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(err) => {
                return Err(ServerError::Internal(format!(
                    "failed to read memory directory: {err}"
                )));
            }
        };

        for entry in entries {
            let entry = entry.map_err(|err| {
                ServerError::Internal(format!("failed to read memory directory entry: {err}"))
            })?;
            let path = entry.path();
            let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !path.is_file() || !is_valid_memory_filename(filename) {
                continue;
            }
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            let lower = content.to_lowercase();
            let Some(idx) = lower.find(&query) else {
                continue;
            };
            results.push(MemorySearchMatch {
                filename: filename.to_string(),
                snippet: snippet_around(&content, idx, query_len),
                score: 1.0,
            });
        }
        Ok::<_, ServerError>(results)
    })
    .await
    .map_err(|err| ServerError::Internal(format!("memory search task failed: {err}")))??;

    results.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.filename.cmp(&right.filename))
    });
    results.truncate(request.limit.unwrap_or(5).min(25));
    Ok(Json(MemorySearchResponse { results }))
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
    let started_at = chrono::Utc::now();
    let clock = std::time::Instant::now();
    let results = state.ask_service.ask(&request).await.map_err(ServerError::ServiceUnavailable)?;
    let elapsed_ms = clock.elapsed().as_millis() as u64;

    // Book the ask against its task as a nested session. Best-effort by
    // design: the providers have already answered and the money is already
    // spent, so failing the response over a bookkeeping write would throw away
    // a result the caller paid for. The failure is logged loudly instead.
    let tenant_ctx = tenant_ctx.map(|Extension(ctx)| ctx).unwrap_or_default();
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

    Ok(Json(AskResponse {
        results,
        asks_spent: spent,
        ask_limit: state.ask_accounting.limit(),
    }))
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
        agentfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{session_id}"),
            events: format!("/api/v1/sessions/{session_id}/events"),
            logs: format!("/api/v1/sessions/{session_id}/logs"),
        },
    };

    let launch_params = TaskLaunchParamsRecord {
        id: 0,
        session_id: session_id.clone(),
        prompt: request.prompt.clone(),
        repo_url: session.vcs.repo_url.clone(),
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
        session,
        logs: Vec::new(),
        events: vec![ah_rest_api_contract::SessionEvent::status(
            SessionStatus::Completed,
            ended_at.timestamp_millis() as u64,
        )],
        observed_timeline: None,
        fleet_assignment: None,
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

fn ensure_sdk_task(sdk: &SdkAuthContext, task_id: &str) -> ServerResult<()> {
    if sdk.task_id == task_id {
        Ok(())
    } else {
        Err(ServerError::Forbidden(
            "SDK token is scoped to a different task".to_string(),
        ))
    }
}

async fn task_record(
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

fn task_workspace(task: &ah_local_db::TaskRecord, task_id: &str) -> ServerResult<PathBuf> {
    let Some(workspace) = task.workspace_path.as_ref() else {
        return Err(ServerError::BadRequest(format!(
            "Task {task_id} has no workspace path configured"
        )));
    };
    Ok(PathBuf::from(workspace))
}

async fn task_sessions(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<Vec<Session>> {
    state
        .session_store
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
        model: "sonnet".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
    }
}

/// The agent a session falls back to, as the DEPLOYMENT configured it.
///
/// `execution.default-agent` / `execution.default-model` are documented in
/// `specs/Public/Configuration.md` as "the default agent to use when not
/// specified in [the] task creation request", and a sub-session is exactly
/// that case: `specs/Public/Task-Orchestration-SDK.md` §`spawnSession` says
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

fn validate_sub_session_role(role: &str) -> ServerResult<()> {
    match role {
        "implementation" | "coordinator" | "reviewer" | "supervisor" | "research" | "planning"
        | "synthesizer" => Ok(()),
        _ => Err(ServerError::BadRequest(format!(
            "unsupported SDK sub-session role '{role}'"
        ))),
    }
}

fn loop_state_file(workspace: &FsPath) -> PathBuf {
    workspace.join(".ah").join("loop-state").join("loop-state.json")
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
) -> ServerResult<PathBuf> {
    let task = task_record(state, tenant_ctx, task_id).await?;
    Ok(loop_state_file(&task_workspace(&task, task_id)?))
}

async fn read_loop_state_file(path: &FsPath) -> ServerResult<(Value, String)> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => b"{}".to_vec(),
        Err(err) => {
            return Err(ServerError::Internal(format!(
                "failed to read loop-state: {err}"
            )));
        }
    };
    let state_json = serde_json::from_slice(&bytes)
        .map_err(|err| ServerError::BadRequest(format!("loop-state is not valid JSON: {err}")))?;
    Ok((state_json, etag_for_bytes(&bytes)))
}

/// Atomically replace `path` with `bytes` (temp file + rename). The multi-step
/// blocking fs work runs on a blocking thread so the async worker is not stalled.
async fn write_atomic(path: &FsPath, bytes: &[u8]) -> std::io::Result<()> {
    let path = path.to_path_buf();
    let bytes = bytes.to_vec();
    tokio::task::spawn_blocking(move || write_atomic_blocking(&path, &bytes))
        .await
        .map_err(|err| std::io::Error::other(format!("write task failed: {err}")))?
}

fn write_atomic_blocking(path: &FsPath, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp.ah-sdk-write");
    {
        let mut file =
            std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(tmp, path)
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

fn find_milestone_file(workspace: &FsPath, milestone_id: &str) -> ServerResult<PathBuf> {
    let mut candidates = Vec::new();
    discover_milestone_files(workspace, &mut candidates, 0)?;
    if candidates.is_empty() {
        return Err(ServerError::NotFound(
            "no .milestones.org file found for task".to_string(),
        ));
    }

    for candidate in &candidates {
        if let Ok(content) = std::fs::read_to_string(candidate) {
            if content.contains(&format!("** {milestone_id}:")) {
                return Ok(candidate.clone());
            }
        }
    }
    Ok(candidates.remove(0))
}

fn discover_milestone_files(
    dir: &FsPath,
    out: &mut Vec<PathBuf>,
    depth: usize,
) -> ServerResult<()> {
    if depth > 10 || !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir).map_err(|err| {
        ServerError::Internal(format!(
            "failed to read milestone directory '{}': {err}",
            dir.display()
        ))
    })? {
        let entry = entry.map_err(|err| {
            ServerError::Internal(format!("failed to read milestone directory entry: {err}"))
        })?;
        let path = entry.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with('.'))
        {
            continue;
        }
        if path.is_dir() {
            discover_milestone_files(&path, out, depth + 1)?;
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".milestones.org"))
        {
            out.push(path);
        }
    }
    out.sort();
    Ok(())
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

fn insert_milestone_entry(file: &FsPath, milestone_id: &str, entry: &str) -> ServerResult<()> {
    let content = std::fs::read_to_string(file).map_err(|err| {
        ServerError::Internal(format!(
            "failed to read milestone file '{}': {err}",
            file.display()
        ))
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
    write_atomic_blocking(file, new_content.as_bytes()).map_err(|err| {
        ServerError::Internal(format!(
            "failed to append milestone entry to '{}': {err}",
            file.display()
        ))
    })
}

async fn memory_dir(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> ServerResult<PathBuf> {
    let task = task_record(state, tenant_ctx, task_id).await?;
    Ok(task_workspace(&task, task_id)?.join(".ah").join("memory"))
}

async fn memory_file_path(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    filename: &str,
) -> ServerResult<PathBuf> {
    if !is_valid_memory_filename(filename) {
        return Err(ServerError::BadRequest(format!(
            "memory filename '{filename}' must match ^[a-z0-9][a-z0-9-]{{0,62}}\\.md$"
        )));
    }
    Ok(memory_dir(state, tenant_ctx, task_id).await?.join(filename))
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

async fn enforce_memory_size(path: &FsPath, bytes: &[u8]) -> ServerResult<()> {
    if bytes.len() as u64 > MEMORY_FILE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "memory file exceeds {} bytes",
            MEMORY_FILE_LIMIT_BYTES
        )));
    }
    let dir = path.parent().ok_or_else(|| {
        ServerError::Internal(format!("memory path '{}' has no parent", path.display()))
    })?;
    // `memory_tree_size` walks the directory (blocking fs I/O); run it on a
    // blocking thread so the async worker is not stalled.
    let dir = dir.to_path_buf();
    let exclude = path.to_path_buf();
    let total_without_current =
        tokio::task::spawn_blocking(move || memory_tree_size(&dir, Some(&exclude)))
            .await
            .map_err(|err| ServerError::Internal(format!("memory size task failed: {err}")))??;
    if total_without_current + bytes.len() as u64 > MEMORY_WORKSPACE_LIMIT_BYTES {
        return Err(ServerError::PayloadTooLarge(format!(
            "memory workspace exceeds {} bytes",
            MEMORY_WORKSPACE_LIMIT_BYTES
        )));
    }
    Ok(())
}

fn memory_tree_size(dir: &FsPath, exclude: Option<&FsPath>) -> ServerResult<u64> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut total = 0;
    for entry in std::fs::read_dir(dir).map_err(|err| {
        ServerError::Internal(format!(
            "failed to read memory directory '{}': {err}",
            dir.display()
        ))
    })? {
        let entry = entry.map_err(|err| {
            ServerError::Internal(format!("failed to read memory directory entry: {err}"))
        })?;
        let path = entry.path();
        if exclude.is_some_and(|excluded| path == excluded) {
            continue;
        }
        if path.is_file() {
            total += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        }
    }
    Ok(total)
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

    /// A sub-session may name its agent with the ONE WORD a loop has.
    ///
    /// `ah implement --agent codex` knows a name, not a version, a model, a
    /// display name and a settings map. Requiring the full `AgentChoice` is
    /// what left the field unused in practice, so every phase ran the default
    /// agent whatever the operator asked for.
    #[test]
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

    /// An unknown name does NOT fall back to the default agent.
    ///
    /// A caller that asked for `codex` and silently got Claude has been
    /// answered by something it did not ask for, and nothing in the response
    /// says so. `resolve` returns `None` so the handler can answer 400.
    #[test]
    fn a_sub_session_naming_an_unknown_agent_does_not_fall_back_to_the_default() {
        let unknown = SubSessionAgent::Name("not-an-agent".to_string());
        assert!(
            unknown.resolve(&default_agent()).is_none(),
            "an unknown agent name must be a request error, not the default agent"
        );
    }

    #[test]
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
    fn snippet_is_bounded() {
        let snippet = snippet_around("alpha beta gamma delta", 6, 4);
        assert!(snippet.contains("beta"));
        assert!(snippet.len() <= "alpha beta gamma delta".len());
    }

    #[tokio::test]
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
        };
        let request = |parent: &str| SpawnSubSessionRequest {
            role: "reviewer".to_string(),
            prompt: "review the team-owned task".to_string(),
            agent: None,
            parent_session_ids: vec![parent.to_string()],
            continues_from: None,
            compaction_prompt: None,
            labels: HashMap::new(),
            metadata: Value::Null,
            timeout_minutes: None,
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
}
