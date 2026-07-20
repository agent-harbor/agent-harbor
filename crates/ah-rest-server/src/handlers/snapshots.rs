// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS task-management snapshot REST endpoints.

use crate::{
    agentfs_snapshots::CreateAgentFsSnapshot,
    config::DeploymentMode,
    error::{ServerError, ServerResult},
    handlers::agentfs::{
        allow_unscoped_agentfs, require_agentfs_branch_reference_access,
        require_agentfs_snapshot_access, tenant_id_string,
    },
    handlers::tasks::validate_workspace_path,
    state::AppState,
};
use ah_local_db::{RepoStore, SessionStore as DbSessionStore, TenantContext};
use ah_rest_api_contract::redaction::RedactionPolicy;
use ah_rest_api_contract::{
    CreateSnapshotRequest, DeleteSnapshotResponse, FilterQuery, ListSnapshotsQuery,
    SnapshotDiffQuery, SnapshotMetadata,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::Response,
};

use crate::handlers::sessions::redacted_json_response;
use std::path::Path as FsPath;

pub async fn list_snapshots(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ListSnapshotsQuery>,
) -> ServerResult<Response> {
    // S2: owner scope — no redaction. The redacting seam is `..._scoped`.
    list_snapshots_scoped(&tenant_ctx, &state, query, RedactionPolicy::None).await
}

/// Redaction milestone **S2**: policy-aware `list_snapshots` builder. The public
/// handler passes [`RedactionPolicy::None`] (behavior unchanged this stage); a
/// later stage wires an external viewer scope to a redacting policy so snapshot
/// labels are scrubbed. See [`redacted_json_response`].
async fn list_snapshots_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    query: ListSnapshotsQuery,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    if let Some(workspace_path) = query.workspace_path.as_deref() {
        validate_workspace_path(workspace_path, &state.config.execution)
            .map_err(|err| ServerError::BadRequest(format!("Invalid workspace path: {}", err)))?;
    }

    let response = state.agentfs_snapshots.list_snapshots_for_tenant(
        &query,
        &tenant_id_string(tenant_ctx),
        allow_unscoped_agentfs(state),
    )?;
    Ok(redacted_json_response(response, policy))
}

pub async fn create_snapshot(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateSnapshotRequest>,
) -> ServerResult<(StatusCode, Json<SnapshotMetadata>)> {
    let workspace_path = resolve_snapshot_workspace(&state, &tenant_ctx, &request).await?;
    if let Some(branch_id) = request.branch_id.as_deref() {
        require_agentfs_branch_reference_access(&state, &tenant_ctx, branch_id)?;
    }
    let snapshot = state.agentfs_snapshots.create_snapshot(CreateAgentFsSnapshot {
        workspace_path,
        session_id: request.session_id,
        branch_id: request.branch_id,
        name: request.name,
        tenant_id: Some(tenant_id_string(&tenant_ctx)),
    })?;

    Ok((StatusCode::CREATED, Json(snapshot)))
}

pub async fn get_snapshot(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Response> {
    // S2: owner scope — no redaction. The redacting seam is `..._scoped`.
    get_snapshot_scoped(&tenant_ctx, &state, id, RedactionPolicy::None).await
}

/// Redaction milestone **S2**: policy-aware `get_snapshot` builder. The public
/// handler passes [`RedactionPolicy::None`]. See [`redacted_json_response`].
async fn get_snapshot_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    id: String,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    require_agentfs_snapshot_access(state, tenant_ctx, &id)?;
    Ok(redacted_json_response(
        state.agentfs_snapshots.get_snapshot(&id)?,
        policy,
    ))
}

pub async fn delete_snapshot(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<DeleteSnapshotResponse>> {
    require_agentfs_snapshot_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentfs_snapshots.delete_snapshot(&id)?))
}

pub async fn diff_snapshots(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<SnapshotDiffQuery>,
) -> ServerResult<Response> {
    // S2: owner scope — no redaction. The redacting seam is `..._scoped`.
    diff_snapshots_scoped(&tenant_ctx, &state, id, query, RedactionPolicy::None).await
}

/// Redaction milestone **S2**: policy-aware `diff_snapshots` builder. The public
/// handler passes [`RedactionPolicy::None`] (behavior unchanged this stage); a
/// later stage wires an external viewer scope to a redacting policy so the diff
/// content is scrubbed. See [`redacted_json_response`].
async fn diff_snapshots_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    id: String,
    query: SnapshotDiffQuery,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    require_agentfs_snapshot_access(state, tenant_ctx, &id)?;
    require_agentfs_snapshot_access(state, tenant_ctx, &query.against)?;
    Ok(redacted_json_response(
        state.agentfs_snapshots.diff_snapshots(&id, &query.against)?,
        policy,
    ))
}

pub async fn reject_snapshot_mutation(
    Path((id, path)): Path<(String, String)>,
) -> ServerResult<()> {
    Err(ServerError::Forbidden(format!(
        "snapshot '{}' path '{}' is immutable; mutate a branch head instead",
        id, path
    )))
}

async fn resolve_snapshot_workspace(
    state: &AppState,
    tenant_ctx: &TenantContext,
    request: &CreateSnapshotRequest,
) -> ServerResult<String> {
    let (workspace_path, raw_workspace_path) =
        if let Some(workspace_path) = request.workspace_path.clone() {
            (workspace_path, true)
        } else if let Some(session_id) = request.session_id.as_deref() {
            let Some(session) = state
                .session_store
                .get_session_for_tenant(
                    session_id,
                    &tenant_id_string(tenant_ctx),
                    allow_unscoped_agentfs(state),
                )
                .await?
            else {
                return Err(ServerError::SessionNotFound(session_id.to_string()));
            };
            (session.session.workspace.mount_path, false)
        } else {
            return Err(ServerError::BadRequest(
                "either workspacePath or sessionId is required".to_string(),
            ));
        };

    validate_workspace_path(&workspace_path, &state.config.execution)
        .map_err(|err| ServerError::BadRequest(format!("Invalid workspace path: {}", err)))?;
    if raw_workspace_path {
        require_tenant_snapshot_workspace(state, tenant_ctx, &workspace_path).await?;
    }
    Ok(workspace_path)
}

fn paths_match(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }

    let left = FsPath::new(left);
    let right = FsPath::new(right);
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

async fn tenant_owns_snapshot_workspace(
    state: &AppState,
    tenant_ctx: &TenantContext,
    workspace_path: &str,
) -> ServerResult<bool> {
    if matches!(state.config.deployment_mode, DeploymentMode::SingleUser) {
        return Ok(true);
    }

    let tenant_id = tenant_id_string(tenant_ctx);
    let sessions = state
        .session_store
        .list_sessions_for_tenant(
            &FilterQuery {
                status: None,
                agent: None,
                project_id: None,
                tenant_id: None,
                task_id: None,
                ..FilterQuery::default()
            },
            &tenant_id,
            false,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list tenant sessions: {e}")))?;
    if sessions
        .iter()
        .any(|session| paths_match(&session.workspace.mount_path, workspace_path))
    {
        return Ok(true);
    }

    let db_session_store = DbSessionStore::new(state.db.pool(), tenant_ctx);
    let db_sessions = db_session_store
        .list()
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list tenant session rows: {e}")))?;
    if db_sessions
        .iter()
        .filter_map(|session| session.workspace_path.as_deref())
        .any(|session_workspace_path| paths_match(session_workspace_path, workspace_path))
    {
        return Ok(true);
    }

    let repo_store = RepoStore::new(state.db.pool(), tenant_ctx);
    let repos = repo_store
        .list()
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list tenant repositories: {e}")))?;
    Ok(repos
        .iter()
        .filter_map(|repo| repo.root_path.as_deref())
        .any(|root_path| paths_match(root_path, workspace_path)))
}

async fn require_tenant_snapshot_workspace(
    state: &AppState,
    tenant_ctx: &TenantContext,
    workspace_path: &str,
) -> ServerResult<()> {
    if tenant_owns_snapshot_workspace(state, tenant_ctx, workspace_path).await? {
        Ok(())
    } else {
        Err(ServerError::NotFound("Workspace not found".to_string()))
    }
}
