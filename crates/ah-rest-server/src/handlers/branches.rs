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
    AgentFsBranchDiffResponse, AgentFsBranchInfo, BranchFsMoveRequest, BranchFsMutationResponse,
    CreateAgentFsBranchRequest, DeleteAgentFsBranchResponse, ListAgentFsBranchesQuery,
    ListAgentFsBranchesResponse,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header::IF_MATCH},
    response::{IntoResponse, Response},
};

const EXPECTED_HEAD_HEADER: &str = "x-ah-expected-head";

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

pub async fn write_branch_file(
    State(state): State<AppState>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Response> {
    mutation_response(state.agentfs_snapshots.write_branch_file(
        &id,
        &path,
        body.to_vec(),
        expected_head_from_headers(&headers)?.as_deref(),
    )?)
}

pub async fn create_branch_directory(
    State(state): State<AppState>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    mutation_response(state.agentfs_snapshots.create_branch_directory(
        &id,
        &path,
        expected_head_from_headers(&headers)?.as_deref(),
    )?)
}

pub async fn delete_branch_path(
    State(state): State<AppState>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    mutation_response(state.agentfs_snapshots.delete_branch_path(
        &id,
        &path,
        expected_head_from_headers(&headers)?.as_deref(),
    )?)
}

pub async fn move_branch_path(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<BranchFsMoveRequest>,
) -> ServerResult<Response> {
    mutation_response(state.agentfs_snapshots.move_branch_path(
        &id,
        &request.from,
        &request.to,
        request.overwrite,
        expected_head_from_headers(&headers)?.as_deref(),
    )?)
}

fn mutation_response(mutation: BranchFsMutationResponse) -> ServerResult<Response> {
    let mut response = Json(&mutation).into_response();
    response.headers_mut().insert(
        HeaderName::from_static("x-ah-branch-id"),
        HeaderValue::from_str(&mutation.branch_id)
            .map_err(|err| ServerError::Internal(format!("invalid branch id header: {err}")))?,
    );
    response.headers_mut().insert(
        HeaderName::from_static("x-ah-snapshot-id"),
        HeaderValue::from_str(&mutation.head.head_snapshot_id)
            .map_err(|err| ServerError::Internal(format!("invalid snapshot id header: {err}")))?,
    );
    response.headers_mut().insert(
        HeaderName::from_static("etag"),
        HeaderValue::from_str(&format!("\"{}\"", mutation.head.head_snapshot_id))
            .map_err(|err| ServerError::Internal(format!("invalid ETag header: {err}")))?,
    );
    Ok(response)
}

fn expected_head_from_headers(headers: &HeaderMap) -> ServerResult<Option<String>> {
    let explicit = headers.get(EXPECTED_HEAD_HEADER).map(header_to_string).transpose()?;
    let if_match = headers.get(IF_MATCH).map(header_to_string).transpose()?;
    match (explicit, if_match) {
        (Some(expected), Some(if_match)) if expected != if_match => Err(ServerError::BadRequest(
            "X-AH-Expected-Head and If-Match must name the same branch head".to_string(),
        )),
        (Some(expected), _) => Ok(Some(expected)),
        (_, Some(expected)) => Ok(Some(expected)),
        _ => Ok(None),
    }
}

fn header_to_string(value: &HeaderValue) -> ServerResult<String> {
    value
        .to_str()
        .map(str::trim)
        .map(|value| value.trim_matches('"').to_string())
        .map_err(|_| ServerError::BadRequest("expected head header is not valid UTF-8".to_string()))
}
