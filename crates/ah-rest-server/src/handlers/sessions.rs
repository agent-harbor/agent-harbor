// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session management endpoints
//!
//! A **Session** is a single agent execution, optionally within a **Task**.
//! Sessions can be:
//! - Standalone: Created without a task_id for simple, one-off executions
//! - Task-bound: Created with a task_id for multi-session long-horizon tasks
//!
//! The POST /api/v1/sessions endpoint allows the loop driver to create sessions
//! for each phase of the loop (implementation, coordinator, reviewer, supervisor).

use crate::ServerResult;
use crate::agentfs_snapshots::{CreateAgentFsBranch, safe_agentfs_snapshot_relative_path};
use crate::ahr_events;
use crate::conversation_export;
use crate::error::ServerError;
use crate::handlers::file_content::raw_file_response;
use crate::handlers::tasks::validate_workspace_path;
use crate::models::InternalSession;
use crate::state::AppState;
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_local_db::{TaskLaunchParamsRecord, TaskLaunchParamsStore, TenantContext};
use ah_rest_api_contract::*;
use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, Query, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CONTENT_DISPOSITION, CONTENT_TYPE},
    },
    response::sse::{Event, KeepAlive, Sse},
    response::{IntoResponse, Response},
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures::{Stream, StreamExt, stream};
use serde::Deserialize;
use serde_json::{self, json};
use std::path::PathBuf;
use std::time::Duration;
use std::{convert::Infallible, pin::Pin};
use tokio::sync::broadcast::error::RecvError;
use tokio_stream::wrappers::BroadcastStream;
use tracing::warn;

/// Maximum prompt size; mirrors ACP limits for parity with session/prompt.
const MAX_CONTEXT_CHARS: usize = 16_000;

fn snapshot_reference(snapshot: &SnapshotMetadata) -> SnapshotReference {
    SnapshotReference {
        kind: "snapshot".to_string(),
        id: snapshot.id.clone(),
        content_id: snapshot.content_id.clone(),
    }
}

fn child_workspace_path(parent_workspace: &str, child_session_id: &str) -> ServerResult<PathBuf> {
    let parent_workspace = PathBuf::from(parent_workspace);
    if !parent_workspace.is_absolute() {
        return Err(ServerError::BadRequest(format!(
            "parent session workspace '{}' is not absolute",
            parent_workspace.display()
        )));
    }

    let base = parent_workspace.parent().map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    Ok(base.join(".ah-session-branches").join(child_session_id))
}

async fn resolve_branch_snapshot(
    state: &AppState,
    parent_session_id: &str,
    request: &SessionBranchRequest,
) -> ServerResult<SnapshotMetadata> {
    if request.snapshot_id.is_none() && request.moment_id.is_none() {
        return Err(ServerError::BadRequest(
            "snapshotId or momentId is required".to_string(),
        ));
    }

    let snapshot_by_id = request
        .snapshot_id
        .as_deref()
        .map(|id| state.agentfs_snapshots.get_snapshot(id))
        .transpose()?;

    let snapshot_by_moment = if let Some(moment_id) = request.moment_id.as_deref() {
        let snapshots = state
            .agentfs_snapshots
            .list_snapshots(&ListSnapshotsQuery {
                workspace_path: None,
                session_id: Some(parent_session_id.to_string()),
                branch_id: None,
            })?
            .snapshots;
        snapshots.into_iter().find(|snapshot| {
            snapshot.id == moment_id
                || snapshot.content_id == moment_id
                || snapshot.name.as_deref() == Some(moment_id)
        })
    } else {
        None
    };

    let snapshot = match (snapshot_by_id, snapshot_by_moment) {
        (Some(snapshot), Some(moment_snapshot)) => {
            if snapshot.id != moment_snapshot.id
                && snapshot.content_id != moment_snapshot.content_id
            {
                return Err(ServerError::BadRequest(format!(
                    "snapshotId '{}' does not match momentId '{}'",
                    snapshot.id,
                    request.moment_id.as_deref().unwrap_or_default()
                )));
            }
            snapshot
        }
        (Some(snapshot), None) => snapshot,
        (None, Some(snapshot)) => snapshot,
        (None, None) => {
            return Err(ServerError::NotFound(format!(
                "moment '{}' did not resolve to a snapshot for session '{}'",
                request.moment_id.as_deref().unwrap_or_default(),
                parent_session_id
            )));
        }
    };

    if snapshot.session_id.as_deref() != Some(parent_session_id) {
        return Err(ServerError::BadRequest(format!(
            "snapshot '{}' does not belong to session '{}'",
            snapshot.id, parent_session_id
        )));
    }

    Ok(snapshot)
}

/// Create a new session within a task
///
/// POST /api/v1/sessions
///
/// This endpoint allows creating sessions for each phase of a long-horizon task.
/// Sessions can be:
/// - Standalone: Created without a task_id for simple, one-off executions
/// - Task-bound: Created with a task_id for multi-session long-horizon tasks
///
/// When task_id is provided, the session inherits workspace settings from the task
/// unless explicitly overridden. The role field identifies the session's function
/// in the loop (implementation, coordinator, reviewer, supervisor).
///
/// # Tenant Isolation
///
/// The TenantContext is extracted from request extensions (injected by the tenant
/// middleware). In single-user mode, this is always the default tenant. In multi-tenant
/// mode, it's extracted from the JWT claims.
#[utoipa::path(
    post,
    path = "/api/v1/sessions",
    request_body = CreateSessionRequest,
    responses(
        (status = 201, description = "Session created successfully", body = CreateSessionResponse),
        (status = 400, description = "Invalid request"),
        (status = 404, description = "Task not found (if task_id provided)"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn create_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateSessionRequest>,
) -> ServerResult<Json<CreateSessionResponse>> {
    use ah_local_db::models::{SessionRecord, SessionStore as DbSessionStore};

    // Validate prompt is not empty
    if request.prompt.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "Prompt cannot be empty".to_string(),
        ));
    }

    // Use workspace path from the request
    let workspace_path = request.workspace_path.clone();

    // Validate workspace path if provided
    if let Some(ref ws_path) = workspace_path {
        validate_workspace_path(ws_path, &state.config.execution).map_err(|e| {
            tracing::warn!(
                workspace_path = %ws_path,
                error = %e,
                "Workspace path validation failed - rejecting session creation"
            );
            ServerError::BadRequest(e)
        })?;
    }

    // Generate a session ID
    let session_id = uuid::Uuid::new_v4().to_string();

    // Create the session record using the tenant context from the request
    let session_store = DbSessionStore::new(state.db.pool(), &tenant_ctx);

    // Serialize sandbox config alongside runtime config for later retrieval.
    // We use a wrapper structure that includes both runtime and sandbox configs.
    let runtime_config_json = {
        #[derive(serde::Serialize)]
        struct ExtendedRuntimeConfig {
            #[serde(skip_serializing_if = "Option::is_none")]
            sandbox: Option<SandboxConfig>,
        }
        let extended = ExtendedRuntimeConfig {
            sandbox: request.sandbox.clone(),
        };
        serde_json::to_string(&extended).ok()
    };

    let mut parent_session_ids = request.parent_session_ids.clone();
    if let Some(parent_id) = request.parent_session_id.as_ref() {
        if !parent_session_ids.iter().any(|id| id == parent_id) {
            parent_session_ids.push(parent_id.clone());
        }
    }

    let session_record = SessionRecord {
        id: session_id.clone(),
        task_id: request.task_id.clone(),
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: "queued".to_string(),
        log_path: None,
        workspace_path: workspace_path.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
        ended_at: None,
        agent_config: request.agent.as_ref().map(|a| serde_json::to_string(a).unwrap_or_default()),
        runtime_config: runtime_config_json,
        parent_session_ids: Some(serde_json::to_string(&parent_session_ids).unwrap_or_default()),
        continues_from: request.continues_from.clone(),
        forked_from_session_id: request.parent_session_id.clone(),
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
    };

    session_store.insert(&session_record).await.map_err(|e| {
        tracing::error!(error = %e, session_id = %session_id, "Failed to create session");
        ServerError::Internal(format!("Failed to create session: {}", e))
    })?;

    // Create TaskLaunchParamsRecord with the prompt so the executor can run the agent.
    // This record is required by the TaskExecutor to get the prompt and other launch params.
    let task_store = TaskLaunchParamsStore::new(state.db.pool(), &tenant_ctx);
    let task_launch_params = TaskLaunchParamsRecord {
        id: 0, // Will be set by database
        session_id: session_id.clone(),
        prompt: request.prompt.clone(),
        repo_url: None,
        branch: None,
        commit: None,
        delivery: None,
        instances: None,
        labels: if request.labels.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&request.labels).unwrap_or_default())
        },
        browser_automation: 1, // Default enabled
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: None,
    };

    task_store.insert(&task_launch_params).await.map_err(|e| {
        tracing::error!(error = %e, session_id = %session_id, "Failed to create task launch params");
        ServerError::Internal(format!("Failed to create task launch params: {}", e))
    })?;

    // Register parent-child relationship for event fan-out if parent_session_id is provided
    if let Some(ref parent_id) = request.parent_session_id {
        state
            .session_store
            .register_parent_session(&session_id, parent_id)
            .await
            .map_err(|e| {
                tracing::error!(
                    error = %e,
                    session_id = %session_id,
                    parent_id = %parent_id,
                    "Failed to register parent session"
                );
                ServerError::Internal(format!("Failed to register parent session: {}", e))
            })?;
        tracing::info!(
            session_id = %session_id,
            parent_session_id = %parent_id,
            "Registered parent-child session relationship for event fan-out"
        );
    }

    tracing::info!(
        session_id = %session_id,
        prompt_len = request.prompt.len(),
        has_sandbox = request.sandbox.is_some(),
        "Created session with task launch params"
    );

    Ok(Json(CreateSessionResponse {
        session_id: session_id.clone(),
        task_id: request.task_id,
        status: SessionStatus::Queued,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{}", session_id),
            events: format!("/api/v1/sessions/{}/events", session_id),
            logs: format!("/api/v1/sessions/{}/logs", session_id),
        },
    }))
}

/// List sessions with optional filtering
pub async fn list_sessions(
    State(state): State<AppState>,
    Query(filters): Query<FilterQuery>,
) -> ServerResult<Json<SessionListResponse>> {
    let sessions = state.session_store.list_sessions(&filters).await?;

    // Sessions are already filtered by the session store
    let filtered_sessions = sessions;

    let total = filtered_sessions.len() as u32;

    Ok(Json(SessionListResponse {
        items: filtered_sessions,
        next_page: None, // TODO: Implement pagination
        total: Some(total),
    }))
}

/// Get a specific session
pub async fn get_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<Session>> {
    if let Some(internal_session) = state.session_store.get_session(&session_id).await? {
        Ok(Json(internal_session.session))
    } else {
        Err(ServerError::SessionNotFound(session_id))
    }
}

/// Create a child session from a persisted AgentFS snapshot or minimal moment ID.
///
/// `POST /api/v1/sessions/{id}/branch`
///
/// M10 deliberately resolves only stable persisted references. The child
/// workspace is restored from that snapshot before an AgentFS branch is created,
/// so later parent workspace changes cannot leak into the fork.
pub async fn branch_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(parent_session_id): Path<String>,
    Json(request): Json<SessionBranchRequest>,
) -> ServerResult<(StatusCode, Json<SessionBranchResponse>)> {
    use ah_local_db::models::SessionStore as DbSessionStore;

    let parent = state
        .session_store
        .get_session(&parent_session_id)
        .await?
        .ok_or_else(|| ServerError::SessionNotFound(parent_session_id.clone()))?;

    let snapshot = resolve_branch_snapshot(&state, &parent_session_id, &request).await?;
    let child_session_id = uuid::Uuid::new_v4().to_string();
    let workspace_path =
        child_workspace_path(&parent.session.workspace.mount_path, &child_session_id)?;
    let workspace_mount = workspace_path.to_string_lossy().to_string();

    state.agentfs_snapshots.materialize_snapshot(&snapshot.id, &workspace_path)?;

    let branch_name = request
        .name
        .clone()
        .or_else(|| request.moment_id.as_ref().map(|moment| format!("branch-{moment}")))
        .unwrap_or_else(|| format!("branch-{}", &child_session_id[..8]));
    let branch = state.agentfs_snapshots.create_branch(CreateAgentFsBranch {
        from_snapshot: snapshot.id.clone(),
        session_id: Some(child_session_id.clone()),
        name: Some(branch_name.clone()),
        workspace_path: Some(workspace_mount.clone()),
    })?;

    let now = chrono::Utc::now();
    let status_event = SessionEvent::status(SessionStatus::Queued, now.timestamp_millis() as u64);
    let base_snapshot = branch.base_snapshot.clone();
    let head_snapshot = branch.head_snapshot.clone();
    let injected_message_id = request
        .injected_message
        .as_ref()
        .map(|_| format!("msg-{}", uuid::Uuid::new_v4()));
    let prompt = request
        .injected_message
        .clone()
        .unwrap_or_else(|| parent.session.task.prompt.clone());

    let child_session = Session {
        id: child_session_id.clone(),
        tenant_id: parent.session.tenant_id.clone(),
        project_id: parent.session.project_id.clone(),
        task: TaskInfo {
            prompt: prompt.clone(),
            attachments: parent.session.task.attachments.clone(),
            labels: parent.session.task.labels.clone(),
        },
        agent: parent.session.agent.clone(),
        runtime: parent.session.runtime.clone(),
        workspace: WorkspaceInfo {
            snapshot_provider: parent.session.workspace.snapshot_provider.clone(),
            mount_path: workspace_mount.clone(),
            host: parent.session.workspace.host.clone(),
            devcontainer_details: parent.session.workspace.devcontainer_details.clone(),
        },
        vcs: parent.session.vcs.clone(),
        sandbox: parent.session.sandbox.clone(),
        llm_provider: parent.session.llm_provider.clone(),
        status: SessionStatus::Queued,
        started_at: None,
        ended_at: None,
        parent_session_ids: vec![parent_session_id.clone()],
        continues_from: None,
        forked_from: Some(SessionForkPoint {
            parent_session_id: parent_session_id.clone(),
            moment_id: request.moment_id.clone(),
            snapshot: snapshot_reference(&snapshot),
            branch_id: Some(branch.id.clone()),
        }),
        agentfs_branch_id: Some(branch.id.clone()),
        base_snapshot: Some(base_snapshot.clone()),
        head_snapshot: Some(head_snapshot.clone()),
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{}", child_session_id),
            events: format!("/api/v1/sessions/{}/events", child_session_id),
            logs: format!("/api/v1/sessions/{}/logs", child_session_id),
        },
    };

    let child_internal = InternalSession {
        session: child_session,
        created_at: now,
        updated_at: now,
        logs: vec![],
        events: vec![status_event],
        observed_timeline: None,
    };

    let db_session_store = DbSessionStore::new(state.db.pool(), &tenant_ctx);
    let parent_record = db_session_store
        .get(&parent_session_id)
        .await?
        .ok_or_else(|| ServerError::SessionNotFound(parent_session_id.clone()))?;
    let labels = if parent.session.task.labels.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&parent.session.task.labels).unwrap_or_default())
    };
    let launch_params = TaskLaunchParamsRecord {
        id: 0,
        session_id: child_session_id.clone(),
        prompt,
        repo_url: parent.session.vcs.repo_url.clone(),
        branch: parent.session.vcs.branch.clone(),
        commit: parent.session.vcs.commit.clone(),
        delivery: None,
        instances: Some(1),
        labels,
        browser_automation: 1,
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: Some(workspace_mount.clone()),
    };

    state
        .session_store
        .insert_session(child_internal, parent_record.task_id, Some(launch_params))
        .await
        .map_err(|err| {
            ServerError::Internal(format!("failed to persist branched session: {err}"))
        })?;
    state
        .session_store
        .register_parent_session(&child_session_id, &parent_session_id)
        .await
        .map_err(|err| {
            ServerError::Internal(format!("failed to register session DAG parent: {err}"))
        })?;

    Ok((
        StatusCode::CREATED,
        Json(SessionBranchResponse {
            id: child_session_id,
            name: Some(branch_name),
            parent_session_id: parent_session_id.clone(),
            parent_session_ids: vec![parent_session_id],
            moment_id: request.moment_id,
            snapshot_id: snapshot.id,
            branch_id: branch.id,
            base_snapshot,
            head_snapshot,
            workspace_mount,
            status: SessionStatus::Queued,
            injected_message_id,
        }),
    ))
}

/// Get a snapshot-backed diff for a session.
///
/// `GET /api/v1/sessions/{id}/diff`
///
/// Resolves the session to AgentFS snapshot identities and computes the diff
/// from those persisted snapshots. It never shells out against the live
/// workspace as the primary source of truth.
pub async fn get_session_diff(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SessionDiffResponse>> {
    if state.session_store.get_session(&session_id).await?.is_none() {
        return Err(ServerError::SessionNotFound(session_id));
    }

    let branches = state
        .agentfs_snapshots
        .list_branches(&ListAgentFsBranchesQuery {
            workspace_path: None,
            session_id: Some(session_id.clone()),
        })?
        .branches;

    if let Some(branch) = branches.iter().max_by(|left, right| {
        left.updated_at
            .cmp(&right.updated_at)
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.id.cmp(&right.id))
    }) {
        let diff = state.agentfs_snapshots.diff_branch(&branch.id)?;
        return Ok(Json(SessionDiffResponse {
            subject: SessionReference {
                kind: "session".to_string(),
                id: session_id,
            },
            from: diff.from,
            to: diff.to,
            diff: diff.diff,
            stat: diff.stat,
            files_changed: diff.files_changed,
            lines_added: diff.lines_added,
            lines_removed: diff.lines_removed,
            files: diff.files,
        }));
    }

    let snapshots = state
        .agentfs_snapshots
        .list_snapshots(&ListSnapshotsQuery {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: None,
        })?
        .snapshots;
    let Some(first) = snapshots.first() else {
        return Err(ServerError::NotFound(format!(
            "session '{}' has no AgentFS snapshots to diff",
            session_id
        )));
    };
    let last = snapshots.last().unwrap_or(first);
    let diff = state.agentfs_snapshots.diff_snapshots(&last.id, &first.id)?;

    Ok(Json(SessionDiffResponse {
        subject: SessionReference {
            kind: "session".to_string(),
            id: session_id,
        },
        from: diff.from,
        to: diff.to,
        diff: diff.diff,
        stat: diff.stat,
        files_changed: diff.files_changed,
        lines_added: diff.lines_added,
        lines_removed: diff.lines_removed,
        files: diff.files,
    }))
}

const SESSION_FILE_DEFAULT_PER_PAGE: usize = 50;
const SESSION_FILE_MAX_PER_PAGE: usize = 100;
const SESSION_FILE_DEFAULT_CONTEXT: usize = 3;
const SESSION_FILE_MAX_CONTEXT: usize = 10;

#[derive(Debug, Clone)]
struct SessionFileContext {
    session_id: String,
    base_snapshot: SnapshotReference,
    snapshot: SnapshotReference,
}

/// List files modified between a session's base and selected/head snapshot.
pub async fn list_session_files(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<ListSessionFilesQuery>,
) -> ServerResult<Json<ListSessionFilesResponse>> {
    let context =
        resolve_session_file_context(&state, &session_id, query.snapshot_id.as_deref()).await?;
    let diff = state
        .agentfs_snapshots
        .diff_snapshots(&context.snapshot.id, &context.base_snapshot.id)?;
    let status_filters = status_filters(query.status.as_deref());
    let path_filter = query.path.as_deref();

    let mut items = diff
        .files
        .iter()
        .filter(|file| {
            status_filters
                .as_ref()
                .is_none_or(|filters| filters.iter().any(|status| status == &file.status))
        })
        .filter(|file| {
            path_filter.is_none_or(|filter| {
                path_matches_filter(&file.path, filter)
                    || file
                        .old_path
                        .as_deref()
                        .is_some_and(|old_path| path_matches_filter(old_path, filter))
            })
        })
        .map(|file| session_file_metadata(&state, &context, file))
        .collect::<ServerResult<Vec<_>>>()?;
    items.sort_by(|left, right| left.path.cmp(&right.path));

    let total = items.len();
    let page = query.page.unwrap_or(1).max(1);
    let per_page = query
        .per_page
        .unwrap_or(SESSION_FILE_DEFAULT_PER_PAGE)
        .clamp(1, SESSION_FILE_MAX_PER_PAGE);
    let start = (page - 1).saturating_mul(per_page).min(total);
    let end = start.saturating_add(per_page).min(total);
    let next_page = (end < total).then_some(page + 1);
    let paged_items = items[start..end].to_vec();

    Ok(Json(ListSessionFilesResponse {
        items: paged_items,
        total,
        page,
        per_page,
        next_page,
        base_snapshot: context.base_snapshot,
        snapshot: context.snapshot,
    }))
}

/// Return metadata for one file modified in a session diff.
pub async fn get_session_file_metadata(
    State(state): State<AppState>,
    Path((session_id, path)): Path<(String, String)>,
    Query(query): Query<SessionFileQuery>,
) -> ServerResult<Json<SessionFileMetadata>> {
    let requested_path = normalize_session_request_path(&path)?;
    let context =
        resolve_session_file_context(&state, &session_id, query.snapshot_id.as_deref()).await?;
    let diff = state
        .agentfs_snapshots
        .diff_snapshots(&context.snapshot.id, &context.base_snapshot.id)?;
    let stat = find_session_diff_file(&diff.files, &requested_path).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' file '{}' was not modified in snapshot '{}'",
            session_id, requested_path, context.snapshot.id
        ))
    })?;

    Ok(Json(session_file_metadata(&state, &context, stat)?))
}

/// Read raw file content from a session's selected/head snapshot.
pub async fn read_session_file_content(
    State(state): State<AppState>,
    Path((session_id, path)): Path<(String, String)>,
    Query(query): Query<SessionFileQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    let requested_path = normalize_session_request_path(&path)?;
    let context =
        resolve_session_file_context(&state, &session_id, query.snapshot_id.as_deref()).await?;
    let file = state
        .agentfs_snapshots
        .read_snapshot_file(&context.snapshot.id, &requested_path)?;

    raw_file_response(
        &headers,
        file.bytes,
        &file.content_type,
        file.size_bytes,
        &[
            ("x-ah-session-id", session_id),
            ("x-ah-snapshot-id", file.snapshot_id),
            ("x-ah-file-path", file.path),
        ],
    )
}

/// Return a per-path diff chunk for a file modified in a session.
pub async fn get_session_file_diff(
    State(state): State<AppState>,
    Path((session_id, path)): Path<(String, String)>,
    Query(query): Query<SessionFileDiffQuery>,
) -> ServerResult<Json<SessionFileDiffResponse>> {
    let requested_path = normalize_session_request_path(&path)?;
    let context =
        resolve_session_file_context(&state, &session_id, query.snapshot_id.as_deref()).await?;
    let diff = state
        .agentfs_snapshots
        .diff_snapshots(&context.snapshot.id, &context.base_snapshot.id)?;
    let stat = find_session_diff_file(&diff.files, &requested_path).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' file '{}' was not modified in snapshot '{}'",
            session_id, requested_path, context.snapshot.id
        ))
    })?;
    let chunk = extract_file_diff_chunk(&diff.diff, stat).ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' diff for file '{}' was not found",
            session_id, requested_path
        ))
    })?;

    Ok(Json(SessionFileDiffResponse {
        path: stat.path.clone(),
        old_path: stat.old_path.clone(),
        status: stat.status.clone(),
        diff: chunk,
        lines_added: stat.lines_added,
        lines_removed: stat.lines_removed,
        binary: stat.binary,
        context_lines: query
            .context
            .unwrap_or(SESSION_FILE_DEFAULT_CONTEXT)
            .min(SESSION_FILE_MAX_CONTEXT),
        session_id,
        base_snapshot: context.base_snapshot,
        snapshot: context.snapshot,
    }))
}

async fn resolve_session_file_context(
    state: &AppState,
    session_id: &str,
    snapshot_id: Option<&str>,
) -> ServerResult<SessionFileContext> {
    if state.session_store.get_session(session_id).await?.is_none() {
        return Err(ServerError::SessionNotFound(session_id.to_string()));
    }

    let snapshots = state
        .agentfs_snapshots
        .list_snapshots(&ListSnapshotsQuery {
            workspace_path: None,
            session_id: Some(session_id.to_string()),
            branch_id: None,
        })?
        .snapshots;
    let first = snapshots.first().ok_or_else(|| {
        ServerError::NotFound(format!(
            "session '{}' has no AgentFS snapshots for file browsing",
            session_id
        ))
    })?;

    if let Some(snapshot_id) = snapshot_id {
        let snapshot = state.agentfs_snapshots.get_snapshot(snapshot_id)?;
        if snapshot.session_id.as_deref() != Some(session_id) {
            return Err(ServerError::BadRequest(format!(
                "snapshot '{}' does not belong to session '{}'",
                snapshot.id, session_id
            )));
        }

        let base_snapshot = snapshot
            .branch_id
            .as_deref()
            .and_then(|branch_id| state.agentfs_snapshots.get_branch(branch_id).ok())
            .map(|branch| branch.base_snapshot)
            .unwrap_or_else(|| snapshot_reference(first));

        return Ok(SessionFileContext {
            session_id: session_id.to_string(),
            base_snapshot,
            snapshot: snapshot_reference(&snapshot),
        });
    }

    let branches = state
        .agentfs_snapshots
        .list_branches(&ListAgentFsBranchesQuery {
            workspace_path: None,
            session_id: Some(session_id.to_string()),
        })?
        .branches;
    if let Some(branch) = branches.iter().max_by(|left, right| {
        left.updated_at
            .cmp(&right.updated_at)
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.id.cmp(&right.id))
    }) {
        return Ok(SessionFileContext {
            session_id: session_id.to_string(),
            base_snapshot: branch.base_snapshot.clone(),
            snapshot: branch.head_snapshot.clone(),
        });
    }

    let last = snapshots.last().unwrap_or(first);
    Ok(SessionFileContext {
        session_id: session_id.to_string(),
        base_snapshot: snapshot_reference(first),
        snapshot: snapshot_reference(last),
    })
}

fn normalize_session_request_path(path: &str) -> ServerResult<String> {
    Ok(safe_agentfs_snapshot_relative_path(path)?.to_string_lossy().replace('\\', "/"))
}

fn session_file_metadata(
    state: &AppState,
    context: &SessionFileContext,
    stat: &SnapshotDiffFileStat,
) -> ServerResult<SessionFileMetadata> {
    let content = if stat.status == "deleted" {
        None
    } else {
        match state.agentfs_snapshots.read_snapshot_file(&context.snapshot.id, &stat.path) {
            Ok(file) => Some(file),
            Err(ServerError::NotFound(_)) => None,
            Err(err) => return Err(err),
        }
    };

    Ok(SessionFileMetadata {
        path: stat.path.clone(),
        old_path: stat.old_path.clone(),
        status: stat.status.clone(),
        lines_added: stat.lines_added,
        lines_removed: stat.lines_removed,
        binary: content.as_ref().map(|file| file.binary).unwrap_or(stat.binary),
        size_bytes: content.as_ref().map(|file| file.size_bytes),
        content_type: content.map(|file| file.content_type),
        session_id: context.session_id.clone(),
        base_snapshot: context.base_snapshot.clone(),
        snapshot: context.snapshot.clone(),
    })
}

fn find_session_diff_file<'a>(
    files: &'a [SnapshotDiffFileStat],
    path: &str,
) -> Option<&'a SnapshotDiffFileStat> {
    files
        .iter()
        .find(|file| file.path == path || file.old_path.as_deref() == Some(path))
}

fn status_filters(status: Option<&str>) -> Option<Vec<String>> {
    let filters = status?
        .split(',')
        .map(str::trim)
        .filter(|status| !status.is_empty() && *status != "all")
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    (!filters.is_empty()).then_some(filters)
}

fn path_matches_filter(path: &str, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    if !filter.contains('*') {
        return path.contains(filter);
    }

    let mut remainder = path;
    let anchored_start = !filter.starts_with('*');
    let anchored_end = !filter.ends_with('*');
    let parts = filter.split('*').filter(|part| !part.is_empty()).collect::<Vec<_>>();
    if parts.is_empty() {
        return true;
    }

    for (index, part) in parts.iter().enumerate() {
        let Some(position) = remainder.find(part) else {
            return false;
        };
        if index == 0 && anchored_start && position != 0 {
            return false;
        }
        remainder = &remainder[position + part.len()..];
    }

    !anchored_end || remainder.is_empty()
}

fn extract_file_diff_chunk(diff: &str, stat: &SnapshotDiffFileStat) -> Option<String> {
    let mut current = String::new();
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") && !current.is_empty() {
            if chunk_matches_file(&current, stat) {
                return Some(current);
            }
            current = String::new();
        }
        current.push_str(line);
    }

    if !current.is_empty() && chunk_matches_file(&current, stat) {
        return Some(current);
    }

    None
}

fn chunk_matches_file(chunk: &str, stat: &SnapshotDiffFileStat) -> bool {
    let Some(header) = chunk.lines().next() else {
        return false;
    };
    let Some((old_path, new_path)) = parse_diff_header_paths(header) else {
        return false;
    };
    old_path == stat.path
        || new_path == stat.path
        || stat.old_path.as_deref() == Some(old_path.as_str())
        || stat.old_path.as_deref() == Some(new_path.as_str())
}

fn parse_diff_header_paths(header: &str) -> Option<(String, String)> {
    let rest = header.strip_prefix("diff --git ")?;
    let (old_path, new_path) = rest.split_once(" b/")?;
    Some((
        strip_diff_prefix(old_path),
        strip_diff_prefix(&format!("b/{new_path}")),
    ))
}

fn strip_diff_prefix(path: &str) -> String {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
        .to_string()
}

/// Update a session (placeholder)
pub async fn update_session(
    State(_state): State<AppState>,
    Path(_session_id): Path<String>,
) -> ServerResult<Json<Session>> {
    Err(ServerError::NotImplemented("Session updates".to_string()))
}

/// Delete/cancel a session
pub async fn delete_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<()> {
    // Stop the task if it's running
    if let Some(controller) = state.task_controller.as_ref() {
        let _ = controller.stop_task(&session_id).await;
    }

    // Delete from database
    state.session_store.delete_session(&session_id).await?;
    Ok(())
}

/// Stop a session gracefully
pub async fn stop_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<()> {
    if let Some(mut internal_session) = state.session_store.get_session(&session_id).await? {
        if let Some(controller) = state.task_controller.as_ref() {
            controller
                .stop_task(&session_id)
                .await
                .map_err(|e| ServerError::Internal(format!("failed to stop session: {e}")))?;
        } else if !matches!(
            internal_session.session.status,
            SessionStatus::Completed
                | SessionStatus::Failed
                | SessionStatus::Cancelled
                | SessionStatus::Stopped
        ) {
            internal_session.session.status = SessionStatus::Stopped;
            internal_session.session.ended_at = Some(chrono::Utc::now());
            state.session_store.update_session(&session_id, &internal_session).await?;
        }
        Ok(())
    } else {
        Err(ServerError::SessionNotFound(session_id))
    }
}

/// Pause a session
pub async fn pause_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<()> {
    if let Some(mut internal_session) = state.session_store.get_session(&session_id).await? {
        internal_session.session.status = SessionStatus::Pausing;
        state.session_store.update_session(&session_id, &internal_session).await?;
        Ok(())
    } else {
        Err(ServerError::SessionNotFound(session_id))
    }
}

/// Resume a session
pub async fn resume_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<()> {
    if let Some(mut internal_session) = state.session_store.get_session(&session_id).await? {
        internal_session.session.status = SessionStatus::Resuming;
        state.session_store.update_session(&session_id, &internal_session).await?;
        Ok(())
    } else {
        Err(ServerError::SessionNotFound(session_id))
    }
}

/// Inject a prompt/message into a running session.
pub async fn prompt_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(payload): Json<SessionPromptRequest>,
) -> ServerResult<Json<SessionPromptResponse>> {
    let message = payload.prompt.trim();
    if message.is_empty() {
        return Err(ServerError::BadRequest("prompt cannot be empty".into()));
    }
    let message_chars = message.chars().count();
    if message_chars > MAX_CONTEXT_CHARS {
        return Ok(Json(SessionPromptResponse {
            session_id,
            accepted: false,
            stop_reason: Some("context_limit".into()),
            limit_chars: Some(MAX_CONTEXT_CHARS),
            used_chars: Some(message_chars),
            current_chars: Some(0),
            over_limit_by: Some(message_chars.saturating_sub(MAX_CONTEXT_CHARS)),
            remaining_chars: Some(0),
        }));
    }

    let Some(mut session) = state.session_store.get_session(&session_id).await? else {
        return Err(ServerError::SessionNotFound(session_id));
    };

    // Reject prompts when a session is paused to align with REST spec language.
    if matches!(
        session.session.status,
        SessionStatus::Paused | SessionStatus::Pausing
    ) {
        return Err(ServerError::BadRequest(
            "session is paused; resume before prompting".into(),
        ));
    }

    let current_context = current_context_chars(&state, &session_id, &session.session).await?;
    if current_context + message_chars > MAX_CONTEXT_CHARS {
        let over_by = current_context + message_chars - MAX_CONTEXT_CHARS;
        let remaining = MAX_CONTEXT_CHARS.saturating_sub(current_context);
        return Ok(Json(SessionPromptResponse {
            session_id,
            accepted: false,
            stop_reason: Some("context_limit".into()),
            limit_chars: Some(MAX_CONTEXT_CHARS),
            used_chars: Some(current_context + message_chars),
            current_chars: Some(current_context),
            over_limit_by: Some(over_by),
            remaining_chars: Some(remaining),
        }));
    }

    // Ensure session is marked running and event stream is primed.
    if matches!(
        session.session.status,
        SessionStatus::Queued | SessionStatus::Provisioning
    ) {
        session.session.status = SessionStatus::Running;
        state.session_store.update_session(&session_id, &session).await?;
        state
            .session_store
            .add_session_event(
                &session_id,
                SessionEvent::status(
                    SessionStatus::Running,
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await?;
    }

    state
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                format!("user: {}", message),
                None,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await?;

    let controller = state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("live prompt delivery unavailable".into()))?;
    controller
        .inject_message(&session_id, message)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to deliver prompt: {e}")))?;

    Ok(Json(SessionPromptResponse {
        session_id,
        accepted: true,
        stop_reason: None,
        limit_chars: None,
        used_chars: None,
        current_chars: None,
        over_limit_by: None,
        remaining_chars: None,
    }))
}

/// Get session logs
pub async fn get_session_logs(
    State(_state): State<AppState>,
    Path(_session_id): Path<String>,
    Query(_query): Query<LogQuery>,
) -> ServerResult<Json<SessionLogsResponse>> {
    // Placeholder implementation - return empty logs
    Ok(Json(SessionLogsResponse {
        items: vec![],
        next_page: None,
    }))
}

type SessionSseStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

/// Stream session events via SSE
pub async fn stream_session_events(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Sse<SessionSseStream>> {
    tracing::info!(session_id = %session_id, "SSE: stream_session_events called");

    // IMPORTANT: Subscribe to the live broadcaster BEFORE fetching history.
    // This closes the race where events are broadcast after we fetch history
    // but before we subscribe — which would cause those events to be lost.
    // With subscribe-first, any events broadcast during the history fetch
    // are captured by the subscription.
    let live_receiver = state.session_store.subscribe_session_events(&session_id).await;

    // Fetch historical events (from in-memory store or AHR file).
    let mut history = state.session_store.get_session_events(&session_id).await?;

    // If no in-memory events and we have a recordings dir, try reconstructing
    // from the AHR events file (historic session replay).
    if history.is_empty() {
        if let Some(ref recordings_dir) = state.config.recordings_dir {
            let events_path = ahr_events::events_ahr_path(recordings_dir, &session_id);
            match ahr_events::reconstruct_session_events(&events_path) {
                Ok(ahr_history) if !ahr_history.is_empty() => {
                    tracing::info!(
                        session_id = %session_id,
                        event_count = ahr_history.len(),
                        "SSE: reconstructed events from AHR file"
                    );
                    history = ahr_history;
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(
                        session_id = %session_id,
                        error = %e,
                        "SSE: failed to reconstruct events from AHR"
                    );
                }
            }
        }
    }

    let history_stream = stream::iter(history.into_iter().map(session_event_to_sse));

    let stream: SessionSseStream = if let Some(receiver) = live_receiver {
        tracing::info!(
            session_id = %session_id,
            "SSE: subscribed successfully, sending historical + live events"
        );
        let live_stream = BroadcastStream::new(receiver).filter_map(|result| async move {
            match result {
                Ok(event) => {
                    tracing::debug!("SSE: broadcasting live event: {:?}", event);
                    Some(session_event_to_sse(event))
                }
                Err(_) => None,
            }
        });
        Box::pin(history_stream.chain(live_stream))
    } else {
        tracing::info!(
            session_id = %session_id,
            "SSE: no live broadcaster, serving historical events only"
        );
        Box::pin(history_stream)
    };

    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")))
}

/// Stream PTY output for a session (backlog + live) via SSE.
pub async fn stream_session_pty(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Sse<SessionSseStream>> {
    let controller = state
        .task_controller
        .as_ref()
        .ok_or_else(|| ServerError::NotImplemented("PTY streaming not available".into()))?;

    let (backlog, receiver) = controller.subscribe_pty(&session_id).await.map_err(|_| {
        ServerError::NotImplemented("PTY streaming not available for this session".into())
    })?;

    let history_stream = stream::iter(backlog.into_iter().map(pty_to_sse));
    let live_stream = stream::unfold(receiver, move |mut rx| {
        let session_id = session_id.clone();
        async move {
            match rx.recv().await {
                Ok(msg) => Some((pty_to_sse(msg), rx)),
                Err(RecvError::Lagged(skipped)) => {
                    warn!(
                        session_id = %session_id,
                        skipped,
                        "Evicting SSE PTY subscriber after lag"
                    );
                    None
                }
                Err(RecvError::Closed) => None,
            }
        }
    });

    let combined: SessionSseStream = Box::pin(history_stream.chain(live_stream));

    Ok(Sse::new(combined)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")))
}

/// Check if the history contains a terminal status event (completed, failed, cancelled, stopped).
#[allow(dead_code)]
fn history_has_terminal_status(history: &[SessionEvent]) -> bool {
    history.iter().any(|event| {
        if let SessionEvent::Status(ref status_event) = event {
            matches!(
                status_event.status,
                SessionStatus::Completed
                    | SessionStatus::Failed
                    | SessionStatus::Cancelled
                    | SessionStatus::Stopped
            )
        } else {
            false
        }
    })
}

fn session_event_to_sse(event: SessionEvent) -> Result<Event, Infallible> {
    let payload = serde_json::to_string(&event).unwrap_or_else(|_| "{}".into());
    Ok(Event::default().event("session").data(payload))
}

fn pty_to_sse(msg: TaskManagerMessage) -> Result<Event, Infallible> {
    match msg {
        TaskManagerMessage::PtyData(bytes) => {
            let payload = json!({
                "type": "terminal",
                "encoding": "base64",
                "data": B64.encode(bytes),
                "timestamp": chrono::Utc::now().timestamp_millis(),
            });
            Ok(Event::default().event("pty").data(payload.to_string()))
        }
        TaskManagerMessage::PtyResize((cols, rows)) => {
            let payload = json!({
                "type": "terminal_resize",
                "cols": cols,
                "rows": rows,
                "timestamp": chrono::Utc::now().timestamp_millis(),
            });
            Ok(Event::default().event("pty").data(payload.to_string()))
        }
        TaskManagerMessage::CommandChunk(chunk) => {
            let payload = json!({
                "type": "terminal",
                "executionId": String::from_utf8_lossy(&chunk.execution_id),
                "stream": if chunk.stream == 1 { "stderr" } else { "stdout" },
                "encoding": "base64",
                "data": B64.encode(&chunk.data),
                "timestamp": chrono::Utc::now().timestamp_millis(),
            });
            Ok(Event::default().event("pty").data(payload.to_string()))
        }
        _ => Ok(Event::default().event("pty").data("{}")),
    }
}

#[derive(Deserialize)]
pub struct EventHistoryQuery {
    /// Maximum number of events to return (default 50, max 200)
    #[serde(default = "default_history_limit")]
    pub limit: usize,
    /// Only return events before this timestamp (milliseconds since epoch)
    pub before: Option<u64>,
}

fn default_history_limit() -> usize {
    50
}

/// Get paginated session event history.
///
/// GET /api/v1/sessions/:id/events/history?limit=50&before=<timestamp_ms>
///
/// Returns the most recent events in reverse chronological order (newest first).
/// Use the `before` cursor to paginate backwards through older events.
pub async fn get_session_events_history(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<EventHistoryQuery>,
) -> ServerResult<Json<serde_json::Value>> {
    let limit = query.limit.min(200);

    // Get all events for this session (from memory or AHR)
    let mut all_events = state.session_store.get_session_events(&session_id).await?;

    // AHR fallback for historic sessions
    if all_events.is_empty() {
        if let Some(ref recordings_dir) = state.config.recordings_dir {
            let events_path = ahr_events::events_ahr_path(recordings_dir, &session_id);
            if let Ok(ahr_events) = ahr_events::reconstruct_session_events(&events_path) {
                all_events = ahr_events;
            }
        }
    }

    let total_count = all_events.len();

    // Filter by before timestamp if specified
    let filtered: Vec<_> = if let Some(before_ts) = query.before {
        all_events.into_iter().filter(|e| e.timestamp() < before_ts).collect()
    } else {
        all_events
    };

    // Take the last `limit` events (most recent)
    let page_start = filtered.len().saturating_sub(limit);
    let page = &filtered[page_start..];
    let has_more = page_start > 0;

    let oldest_timestamp = page.first().map(|e| e.timestamp()).unwrap_or(0);

    // Serialize events in reverse chronological order (newest first)
    let events_json: Vec<serde_json::Value> =
        page.iter().rev().map(|e| serde_json::to_value(e).unwrap_or_default()).collect();

    Ok(Json(json!({
        "events": events_json,
        "has_more": has_more,
        "oldest_timestamp": oldest_timestamp,
        "total_count": total_count,
    })))
}

async fn current_context_chars(
    state: &AppState,
    session_id: &str,
    session: &Session,
) -> ServerResult<usize> {
    let mut total = session.task.prompt.chars().count();
    if let Ok(events) = state.session_store.get_session_events(session_id).await {
        for event in events {
            if let SessionEvent::Log(log) = event {
                let msg = String::from_utf8_lossy(&log.message);
                if let Some(stripped) = msg.strip_prefix("user: ") {
                    total += stripped.chars().count();
                }
            }
        }
    }
    Ok(total)
}

/// Get session info (fleet and endpoints)
pub async fn get_session_info(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SessionInfoResponse>> {
    if let Some(internal_session) = state.session_store.get_session(&session_id).await? {
        let session = &internal_session.session;
        let response = SessionInfoResponse {
            id: session.id.clone(),
            status: session.status.clone(),
            fleet: FleetInfo {
                leader: "localhost".to_string(), // placeholder
                followers: vec![],               // placeholder
            },
            endpoints: SessionEndpoints {
                events: format!("/api/v1/sessions/{}/events", session_id),
            },
        };
        Ok(Json(response))
    } else {
        Err(ServerError::SessionNotFound(session_id))
    }
}

/// Export a session's conversation as markdown, HTML, or PDF.
///
/// GET /api/v1/sessions/:id/conversation?format=markdown
///
/// Markdown preserves the legacy JSON envelope. HTML and PDF are returned as
/// raw document bodies with export metadata in headers.
pub async fn export_conversation(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<ConversationExportQuery>,
) -> ServerResult<Response> {
    let format = query.format.unwrap_or_else(|| "markdown".to_string()).to_ascii_lowercase();
    let internal_session = state
        .session_store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.clone()))?;

    let session = &internal_session.session;
    let events = load_conversation_export_events(&state, &session_id).await;

    match format.as_str() {
        "markdown" => {
            let content = conversation_export::render_markdown(session, &events);
            Ok(Json(ConversationExportResponse {
                format,
                content,
                session_id,
            })
            .into_response())
        }
        "html" => {
            let html = conversation_export::render_html(session, &events);
            Ok(raw_export_response(
                StatusCode::OK,
                "text/html; charset=utf-8",
                "html",
                &session_id,
                conversation_export::export_filename(&session_id, "html"),
                Body::from(html),
            )?)
        }
        "pdf" => {
            let Some(renderer) = state.pdf_renderer.as_ref() else {
                return Err(ServerError::NotImplemented(
                    "conversation PDF export renderer is not configured".to_string(),
                ));
            };
            let html = conversation_export::render_html(session, &events);
            let pdf = renderer
                .render_pdf(&html)
                .await
                .map_err(|err| ServerError::Internal(format!("PDF render failed: {err}")))?;
            Ok(raw_export_response(
                StatusCode::OK,
                "application/pdf",
                "pdf",
                &session_id,
                conversation_export::export_filename(&session_id, "pdf"),
                Body::from(pdf),
            )?)
        }
        other => Err(ServerError::BadRequest(format!(
            "Unsupported export format: '{}'. Supported formats: markdown, html, pdf.",
            other
        ))),
    }
}

async fn load_conversation_export_events(state: &AppState, session_id: &str) -> Vec<SessionEvent> {
    let Ok(mut events) = state.session_store.get_session_events(session_id).await else {
        return Vec::new();
    };

    if events.is_empty() {
        if let Some(ref recordings_dir) = state.config.recordings_dir {
            let events_path = ahr_events::events_ahr_path(recordings_dir, session_id);
            if let Ok(ahr_events) = ahr_events::reconstruct_session_events(&events_path) {
                events = ahr_events;
            }
        }
    }

    events
}

fn raw_export_response(
    status: StatusCode,
    content_type: &'static str,
    format: &'static str,
    session_id: &str,
    filename: String,
    body: Body,
) -> Result<Response, ServerError> {
    let disposition = format!("attachment; filename=\"{}\"", filename);
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, HeaderValue::from_static(content_type))
        .header("X-Ah-Session-Id", header_value(session_id)?)
        .header("X-Ah-Export-Format", HeaderValue::from_static(format))
        .header(CONTENT_DISPOSITION, header_value(&disposition)?)
        .body(body)
        .map_err(|err| ServerError::Internal(format!("failed to build export response: {err}")))
}

fn header_value(value: &str) -> Result<HeaderValue, ServerError> {
    HeaderValue::from_str(value)
        .map_err(|err| ServerError::Internal(format!("invalid export header value: {err}")))
}
