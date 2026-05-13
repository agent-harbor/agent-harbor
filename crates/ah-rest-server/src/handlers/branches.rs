// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS task-management branch REST endpoints.

use crate::{
    agentfs_snapshots::CreateAgentFsBranch,
    error::{ServerError, ServerResult},
    handlers::tasks::validate_workspace_path,
    state::AppState,
};
use ah_rest_api_contract::{
    AgentFsBranchDiffResponse, AgentFsBranchInfo, CreateAgentFsBranchRequest,
    DeleteAgentFsBranchResponse, ListAgentFsBranchesQuery, ListAgentFsBranchesResponse,
};
use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE},
    },
    response::{IntoResponse, Response},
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
    let range = match parse_range_header(headers.get(RANGE), file.size_bytes) {
        Ok(range) => range,
        Err(RangeHeaderError::Unsatisfiable) => {
            return Ok(range_not_satisfiable(file.size_bytes));
        }
    };

    let (status, start, end, body) = match range {
        Some((start, end)) => {
            let body = file.bytes[start as usize..=end as usize].to_vec();
            (StatusCode::PARTIAL_CONTENT, Some(start), Some(end), body)
        }
        None => (StatusCode::OK, None, None, file.bytes),
    };
    let body_len = body.len();

    let mut response = (status, Body::from(body)).into_response();
    let response_headers = response.headers_mut();
    response_headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response_headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(&file.content_type).map_err(|err| {
            ServerError::Internal(format!("invalid branch file content type: {err}"))
        })?,
    );
    response_headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&body_len.to_string()).map_err(|err| {
            ServerError::Internal(format!("invalid branch file content length: {err}"))
        })?,
    );
    response_headers.insert(
        "X-AH-Branch-Id",
        HeaderValue::from_str(&id)
            .map_err(|err| ServerError::Internal(format!("invalid branch id header: {err}")))?,
    );
    response_headers.insert(
        "X-AH-Snapshot-Id",
        HeaderValue::from_str(&file.head_snapshot_id).map_err(|err| {
            ServerError::Internal(format!("invalid branch snapshot id header: {err}"))
        })?,
    );
    response_headers.insert(
        "X-AH-File-Path",
        HeaderValue::from_str(&file.path)
            .map_err(|err| ServerError::Internal(format!("invalid branch path header: {err}")))?,
    );
    if let (Some(start), Some(end)) = (start, end) {
        response_headers.insert(
            CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{}", file.size_bytes)).map_err(
                |err| ServerError::Internal(format!("invalid branch content range: {err}")),
            )?,
        );
    }

    Ok(response)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeHeaderError {
    Unsatisfiable,
}

fn parse_range_header(
    header: Option<&HeaderValue>,
    size_bytes: u64,
) -> Result<Option<(u64, u64)>, RangeHeaderError> {
    let Some(header) = header else {
        return Ok(None);
    };
    let value = header.to_str().map_err(|_| RangeHeaderError::Unsatisfiable)?;
    let spec = value.strip_prefix("bytes=").ok_or(RangeHeaderError::Unsatisfiable)?;
    if spec.contains(',') {
        return Err(RangeHeaderError::Unsatisfiable);
    }

    let (start_raw, end_raw) = spec.split_once('-').ok_or(RangeHeaderError::Unsatisfiable)?;
    if size_bytes == 0 {
        return Err(RangeHeaderError::Unsatisfiable);
    }

    if start_raw.is_empty() {
        let suffix_len = end_raw.parse::<u64>().map_err(|_| RangeHeaderError::Unsatisfiable)?;
        if suffix_len == 0 {
            return Err(RangeHeaderError::Unsatisfiable);
        }
        let start = size_bytes.saturating_sub(suffix_len);
        return Ok(Some((start, size_bytes - 1)));
    }

    let start = start_raw.parse::<u64>().map_err(|_| RangeHeaderError::Unsatisfiable)?;
    if start >= size_bytes {
        return Err(RangeHeaderError::Unsatisfiable);
    }

    let end = if end_raw.is_empty() {
        size_bytes - 1
    } else {
        end_raw
            .parse::<u64>()
            .map_err(|_| RangeHeaderError::Unsatisfiable)?
            .min(size_bytes - 1)
    };
    if end < start {
        return Err(RangeHeaderError::Unsatisfiable);
    }

    Ok(Some((start, end)))
}

fn range_not_satisfiable(size_bytes: u64) -> Response {
    let mut response = (StatusCode::RANGE_NOT_SATISFIABLE, Body::empty()).into_response();
    response.headers_mut().insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response.headers_mut().insert(
        CONTENT_RANGE,
        HeaderValue::from_str(&format!("bytes */{size_bytes}"))
            .expect("content range header is ASCII"),
    );
    response
}
