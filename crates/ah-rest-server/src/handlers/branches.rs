// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS task-management branch REST endpoints.

use crate::{
    agentfs_snapshots::CreateAgentFsBranch,
    error::{ServerError, ServerResult},
    handlers::file_content::raw_file_response,
    handlers::tasks::validate_workspace_path,
    state::AppState,
};
use ah_rest_api_contract::{
    AgentFsBranchDiffResponse, AgentFsBranchInfo, CreateAgentFsBranchRequest,
    DeleteAgentFsBranchResponse, ListAgentFsBranchesQuery, ListAgentFsBranchesResponse,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};

pub async fn list_branches(
    State(state): State<AppState>,
    Query(query): Query<ListAgentFsBranchesQuery>,
) -> ServerResult<Json<ListAgentFsBranchesResponse>> {
    if let Some(workspace_path) = query.workspace_path.as_deref() {
        validate_workspace_path(workspace_path, &state.config.execution)
            .map_err(|err| ServerError::BadRequest(format!("Invalid workspace path: {}", err)))?;
    }

    Ok(Json(state.agentfs_snapshots.list_branches(&query)?))
}

pub async fn create_branch(
    State(state): State<AppState>,
    Json(request): Json<CreateAgentFsBranchRequest>,
) -> ServerResult<(StatusCode, Json<AgentFsBranchInfo>)> {
    let branch = state.agentfs_snapshots.create_branch(CreateAgentFsBranch {
        from_snapshot: request.from_snapshot,
        session_id: request.session_id,
        name: request.name,
        workspace_path: None,
    })?;

    Ok((StatusCode::CREATED, Json(branch)))
}

pub async fn get_branch(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<AgentFsBranchInfo>> {
    Ok(Json(state.agentfs_snapshots.get_branch(&id)?))
}

pub async fn delete_branch(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<DeleteAgentFsBranchResponse>> {
    Ok(Json(state.agentfs_snapshots.delete_branch(&id)?))
}

pub async fn diff_branch(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<AgentFsBranchDiffResponse>> {
    Ok(Json(state.agentfs_snapshots.diff_branch(&id)?))
}

pub async fn read_branch_file(
    State(state): State<AppState>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    let file = state.agentfs_snapshots.read_branch_file(&id, &path)?;
    raw_file_response(
        &headers,
        file.bytes,
        &file.content_type,
        file.size_bytes,
        &[
            ("x-ah-branch-id", id),
            ("x-ah-snapshot-id", file.snapshot_id),
            ("x-ah-file-path", file.path),
        ],
    )
}
