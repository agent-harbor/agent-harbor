// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS task-management branch REST endpoints.

use crate::{
    agentfs_snapshots::CreateAgentFsBranch,
    config::DeploymentMode,
    error::{ServerError, ServerResult},
    handlers::agentfs::{
        allow_unscoped_agentfs, require_agentfs_branch_access, require_agentfs_snapshot_access,
        tenant_id_string,
    },
    handlers::file_content::raw_file_response,
    handlers::tasks::validate_workspace_path,
    state::AppState,
};
use ah_local_db::TenantContext;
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
use serde_json::json;

const EXPECTED_HEAD_HEADER: &str = "x-ah-expected-head";

pub async fn list_branches(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ListAgentFsBranchesQuery>,
) -> ServerResult<Json<ListAgentFsBranchesResponse>> {
    if let Some(workspace_path) = query.workspace_path.as_deref() {
        validate_workspace_path(workspace_path, &state.config.execution)
            .map_err(|err| ServerError::BadRequest(format!("Invalid workspace path: {}", err)))?;
    }

    Ok(Json(state.agentfs_snapshots.list_branches_for_tenant(
        &query,
        &tenant_id_string(&tenant_ctx),
        allow_unscoped_agentfs(&state),
    )?))
}

pub async fn create_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateAgentFsBranchRequest>,
) -> ServerResult<(StatusCode, Json<AgentFsBranchInfo>)> {
    require_agentfs_snapshot_access(&state, &tenant_ctx, &request.from_snapshot)?;
    if let Some(session_id) = request.session_id.as_deref() {
        let visible = state
            .session_store
            .get_session_for_tenant(
                session_id,
                &tenant_id_string(&tenant_ctx),
                allow_unscoped_agentfs(&state),
            )
            .await?;
        if visible.is_none()
            && !(allow_unscoped_agentfs(&state)
                && state.session_store.get_session(session_id).await?.is_none())
        {
            return Err(ServerError::SessionNotFound(session_id.to_string()));
        }
    }
    let branch = state.agentfs_snapshots.create_branch(CreateAgentFsBranch {
        from_snapshot: request.from_snapshot,
        session_id: request.session_id,
        name: request.name,
        workspace_path: None,
        tenant_id: Some(tenant_id_string(&tenant_ctx)),
    })?;

    Ok((StatusCode::CREATED, Json(branch)))
}

pub async fn get_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<AgentFsBranchInfo>> {
    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentfs_snapshots.get_branch(&id)?))
}

pub async fn delete_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<DeleteAgentFsBranchResponse>> {
    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentfs_snapshots.delete_branch(&id)?))
}

pub async fn diff_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<AgentFsBranchDiffResponse>> {
    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentfs_snapshots.diff_branch(&id)?))
}

pub async fn read_branch_file(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    // M15: if the branch is on a remote executor, dispatch the
    // ReadBranchFile RPC over the enrollment QUIC channel. We do the
    // routing check BEFORE `require_agentfs_branch_access` because the
    // local access check would fail for an executor-resident branch
    // whose snapshots never get persisted to the server-side AgentFS
    // table. The dispatch helper enforces tenant binding internally
    // (see `route_tenant_id`) so cross-tenant requests cannot ride the
    // QUIC channel.
    if let Some(response) = try_dispatch_read_branch_file(&state, &tenant_ctx, &id, &path).await? {
        return Ok(response);
    }

    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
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
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Response> {
    // M15: dispatch to the executor if the branch lives there. The
    // dispatch helper enforces tenant binding internally so a
    // multi-tenant caller cannot ride another tenant's executor
    // channel by submitting a known branch id.
    if let Some(response) =
        try_dispatch_write_branch_file(&state, &tenant_ctx, &id, &path, body.as_ref()).await?
    {
        return Ok(response);
    }

    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    mutation_response(state.agentfs_snapshots.write_branch_file(
        &id,
        &path,
        body.to_vec(),
        expected_head_from_headers(&headers)?.as_deref(),
    )?)
}

/// Enforce that the requester's tenant owns the branch's executor
/// route before dispatching. Executor-resident branches do not have
/// rows in the local AgentFS table, so [`require_agentfs_branch_access`]
/// is not available — instead the router records the owning
/// `tenant_id` when the route is created (see
/// `ExecutorSessionRouter::bind_route_tenant`). This check is the
/// authorization boundary for the dispatch path.
///
/// Rules:
///
/// * `ExecutorRoute::Local` always falls through to the local handler,
///   which performs its own tenant scope check.
/// * In `SingleUser` deployment mode every authenticated request
///   already shares the default tenant, so we accept the dispatch
///   without consulting the binding.
/// * In `MultiTenant` mode the router MUST surface a tenant binding
///   that matches the requester. Unbound routes are treated as
///   unowned and the request is rejected with 404 to avoid disclosing
///   the existence of a branch from another tenant.
async fn route_tenant_binding_matches(
    state: &AppState,
    router: &dyn crate::executor_routing::ExecutorSessionRouter,
    tenant_ctx: &TenantContext,
    branch_id: &str,
    route: &crate::executor_routing::ExecutorRoute,
) -> bool {
    if matches!(route, crate::executor_routing::ExecutorRoute::Local) {
        return true;
    }
    if matches!(state.config.deployment_mode, DeploymentMode::SingleUser) {
        return true;
    }
    let route_tenant = router.route_tenant_id(branch_id).await;
    match route_tenant {
        Some(owner) => owner == tenant_id_string(tenant_ctx),
        None => false,
    }
}

/// M15 helper: dispatch `ReadBranchFile` over the executor's QUIC channel
/// when the branch is executor-resident, or return `Ok(None)` for the
/// local fallback. Returns the structured `503 executor_unreachable`
/// response when the executor's presence is `Lost`/`Reaped`.
async fn try_dispatch_read_branch_file(
    state: &AppState,
    tenant_ctx: &TenantContext,
    branch_id: &str,
    path: &str,
) -> ServerResult<Option<Response>> {
    use crate::executor_routing::{DispatchDecision, current_presence, resolve_executor_dispatch};
    let Some(router) = state.executor_session_router.as_ref() else {
        return Ok(None);
    };
    let Some(route) = router.route_branch(branch_id).await else {
        return Ok(None);
    };
    if !route_tenant_binding_matches(state, router.as_ref(), tenant_ctx, branch_id, &route).await {
        return Err(ServerError::NotFound(format!(
            "branch '{branch_id}' not found"
        )));
    }
    let executor_id_for_presence = match &route {
        crate::executor_routing::ExecutorRoute::Executor { executor_id, .. } => {
            Some(executor_id.clone())
        }
        crate::executor_routing::ExecutorRoute::Local => None,
    };
    let presence = match executor_id_for_presence.as_deref() {
        Some(id) => current_presence(state.executor_presence.as_ref(), id).await,
        None => None,
    };
    let decision = resolve_executor_dispatch(&route, presence.as_ref());

    match decision {
        DispatchDecision::LocalFallback => Ok(None),
        DispatchDecision::Unreachable {
            executor_id,
            presence,
        } => Ok(Some(
            crate::handlers::sessions::executor_unreachable_response(&executor_id, presence),
        )),
        DispatchDecision::Dispatch {
            executor_id,
            client,
        } => {
            let payload = client
                .read_branch_file(branch_id.to_string(), path.to_string())
                .await
                .map_err(|e| {
                    crate::handlers::sessions::map_pull_error("read_branch_file", &executor_id, e)
                })?;
            // Decode the base64 body and re-frame it through the same
            // raw_file_response helper the local path uses, so downstream
            // ETag / content-type behavior stays identical for executor
            // vs server-resident branches.
            use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
            let bytes = B64.decode(&payload.bytes_b64).map_err(|e| {
                ServerError::Internal(format!(
                    "executor {executor_id} returned non-base64 bytes for read_branch_file: {e}"
                ))
            })?;
            let resp = raw_file_response(
                &HeaderMap::new(),
                bytes,
                &payload.content_type,
                payload.size_bytes,
                &[
                    ("x-ah-branch-id", payload.branch_id),
                    ("x-ah-snapshot-id", payload.snapshot_id),
                    ("x-ah-file-path", payload.path),
                ],
            )?;
            Ok(Some(resp))
        }
    }
}

/// M15 helper: dispatch `WriteBranchFile` over the executor's QUIC
/// channel. Same shape as [`try_dispatch_read_branch_file`].
async fn try_dispatch_write_branch_file(
    state: &AppState,
    tenant_ctx: &TenantContext,
    branch_id: &str,
    path: &str,
    body: &[u8],
) -> ServerResult<Option<Response>> {
    use crate::executor_routing::{DispatchDecision, current_presence, resolve_executor_dispatch};
    let Some(router) = state.executor_session_router.as_ref() else {
        return Ok(None);
    };
    let Some(route) = router.route_branch(branch_id).await else {
        return Ok(None);
    };
    if !route_tenant_binding_matches(state, router.as_ref(), tenant_ctx, branch_id, &route).await {
        return Err(ServerError::NotFound(format!(
            "branch '{branch_id}' not found"
        )));
    }
    let executor_id_for_presence = match &route {
        crate::executor_routing::ExecutorRoute::Executor { executor_id, .. } => {
            Some(executor_id.clone())
        }
        crate::executor_routing::ExecutorRoute::Local => None,
    };
    let presence = match executor_id_for_presence.as_deref() {
        Some(id) => current_presence(state.executor_presence.as_ref(), id).await,
        None => None,
    };
    let decision = resolve_executor_dispatch(&route, presence.as_ref());

    match decision {
        DispatchDecision::LocalFallback => Ok(None),
        DispatchDecision::Unreachable {
            executor_id,
            presence,
        } => Ok(Some(
            crate::handlers::sessions::executor_unreachable_response(&executor_id, presence),
        )),
        DispatchDecision::Dispatch {
            executor_id,
            client,
        } => {
            use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
            let bytes_b64 = B64.encode(body);
            let payload = client
                .write_branch_file(branch_id.to_string(), path.to_string(), bytes_b64)
                .await
                .map_err(|e| {
                    crate::handlers::sessions::map_pull_error("write_branch_file", &executor_id, e)
                })?;
            // The executor-resident path doesn't surface a
            // BranchFsMutationResponse (the local handler uses snapshot
            // ids that exist in the local DB; the executor's snapshot
            // ids live in its own AgentFS). We hand the user a thin
            // envelope with just the head snapshot + bytes written;
            // clients that care about per-mutation state on
            // executor-resident branches will get richer payloads
            // when the persistent `sessions.executor_id` column lands.
            let body = json!({
                "branchId": payload.branch_id,
                "headSnapshotId": payload.head_snapshot_id,
                "bytesWritten": payload.bytes_written,
                "executor": executor_id,
            });
            Ok(Some((StatusCode::OK, Json(body)).into_response()))
        }
    }
}

pub async fn create_branch_directory(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    mutation_response(state.agentfs_snapshots.create_branch_directory(
        &id,
        &path,
        expected_head_from_headers(&headers)?.as_deref(),
    )?)
}

pub async fn delete_branch_path(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    mutation_response(state.agentfs_snapshots.delete_branch_path(
        &id,
        &path,
        expected_head_from_headers(&headers)?.as_deref(),
    )?)
}

pub async fn move_branch_path(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<BranchFsMoveRequest>,
) -> ServerResult<Response> {
    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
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
