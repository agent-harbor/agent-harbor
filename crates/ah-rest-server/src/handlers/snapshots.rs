// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS task-management snapshot REST endpoints.

use crate::{
    agentfs_snapshots::CreateAgentFsSnapshot,
    error::{ServerError, ServerResult},
    handlers::agentfs::{
        allow_unscoped_agentfs, require_agentfs_branch_access, require_agentfs_snapshot_access,
        tenant_id_string,
    },
    handlers::tasks::validate_workspace_path,
    state::AppState,
};
use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    CreateSnapshotRequest, DeleteSnapshotResponse, ListSnapshotsQuery, ListSnapshotsResponse,
    SnapshotDiffQuery, SnapshotDiffResponse, SnapshotMetadata,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};

pub async fn list_snapshots(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ListSnapshotsQuery>,
) -> ServerResult<Json<ListSnapshotsResponse>> {
    if let Some(workspace_path) = query.workspace_path.as_deref() {
        validate_workspace_path(workspace_path, &state.config.execution)
            .map_err(|err| ServerError::BadRequest(format!("Invalid workspace path: {}", err)))?;
    }

    let response = state.agentfs_snapshots.list_snapshots_for_tenant(
        &query,
        &tenant_id_string(&tenant_ctx),
        allow_unscoped_agentfs(&state),
    )?;
    Ok(Json(response))
}

pub async fn create_snapshot(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateSnapshotRequest>,
) -> ServerResult<(StatusCode, Json<SnapshotMetadata>)> {
    let workspace_path = resolve_snapshot_workspace(&state, &tenant_ctx, &request).await?;
    if let Some(branch_id) = request.branch_id.as_deref() {
        require_agentfs_branch_access(&state, &tenant_ctx, branch_id)?;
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
) -> ServerResult<Json<SnapshotMetadata>> {
    require_agentfs_snapshot_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentfs_snapshots.get_snapshot(&id)?))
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
) -> ServerResult<Json<SnapshotDiffResponse>> {
    require_agentfs_snapshot_access(&state, &tenant_ctx, &id)?;
    require_agentfs_snapshot_access(&state, &tenant_ctx, &query.against)?;
    Ok(Json(
        state.agentfs_snapshots.diff_snapshots(&id, &query.against)?,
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
    let workspace_path = if let Some(workspace_path) = request.workspace_path.clone() {
        workspace_path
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
        session.session.workspace.mount_path
    } else {
        return Err(ServerError::BadRequest(
            "either workspacePath or sessionId is required".to_string(),
        ));
    };

    validate_workspace_path(&workspace_path, &state.config.execution)
        .map_err(|err| ServerError::BadRequest(format!("Invalid workspace path: {}", err)))?;
    Ok(workspace_path)
}
