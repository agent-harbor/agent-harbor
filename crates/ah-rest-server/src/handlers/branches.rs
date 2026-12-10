// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS task-management branch REST endpoints.

use crate::{
    agentharborfs_snapshots::CreateAgentHarborFsBranch,
    branch_resource_intent::{
        branch_ledger_provider, find_branch_intent, new_branch_owner_id, provision_branch_intent,
        terminate_branch_intent,
    },
    error::{ServerError, ServerResult},
    handlers::agentharborfs::{
        allow_unscoped_agentharborfs, require_agentharborfs_branch_access,
        require_agentharborfs_snapshot_access, tenant_id_string,
    },
    handlers::file_content::raw_file_response,
    handlers::tasks::validate_workspace_path,
    state::AppState,
};
use ah_local_db::{TeamContext, TenantContext, TenantResourceIntentStore};
use ah_rest_api_contract::{
    AgentHarborFsBranchDiffResponse, AgentHarborFsBranchInfo, BranchFsMoveRequest,
    BranchFsMutationResponse, CreateAgentHarborFsBranchRequest, CreateAgentHarborFsBranchTarget,
    DeleteAgentHarborFsBranchResponse, ListAgentHarborFsBranchesQuery,
    ListAgentHarborFsBranchesResponse,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header::IF_MATCH},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::sync::{Arc, Mutex};

const EXPECTED_HEAD_HEADER: &str = "x-ah-expected-head";

pub async fn list_branches(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ListAgentHarborFsBranchesQuery>,
) -> ServerResult<Json<ListAgentHarborFsBranchesResponse>> {
    if let Some(workspace_path) = query.workspace_path.as_deref() {
        // The filter canonicalizes the path on THIS server, which answers
        // whether a tenant-named server directory exists.
        crate::hosted_placement::refuse_server_filesystem(
            &state.config,
            "Filtering branches by workspace path",
        )?;
        validate_workspace_path(workspace_path, &state.config.execution)
            .map_err(|err| ServerError::BadRequest(format!("Invalid workspace path: {}", err)))?;
    }

    Ok(Json(
        state.agentharborfs_snapshots.list_branches_for_tenant(
            &query,
            &tenant_id_string(&tenant_ctx),
            allow_unscoped_agentharborfs(&state),
        )?,
    ))
}

/// Refuse a `?executorId=` target the caller may not use, **before** the
/// caller's branch is provisioned.
///
/// Agentic-UX M9: `ah branch create --executor <id>` names a machine, and the
/// cost of discovering too late that it was the wrong machine is a workspace
/// that has to be torn down. The authority is
/// [`crate::handlers::executors::resolve_executor_target`] — the one place the
/// union of the host registry and the durable gateway leases is computed — so
/// this route cannot refuse a target `ah executor list` had just offered.
///
/// `Ok(None)` means the caller named no executor, which is the ordinary case.
async fn resolve_branch_executor_target(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &TeamContext,
    target: &CreateAgentHarborFsBranchTarget,
) -> ServerResult<Option<String>> {
    let Some(executor_id) =
        target.executor_id.as_deref().map(str::trim).filter(|id| !id.is_empty())
    else {
        return Ok(None);
    };
    crate::handlers::executors::resolve_executor_target(state, tenant_ctx, team_ctx, executor_id)
        .await
        .map(Some)
}

pub async fn create_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(team_ctx): axum::Extension<TeamContext>,
    State(state): State<AppState>,
    Query(target): Query<CreateAgentHarborFsBranchTarget>,
    Json(request): Json<CreateAgentHarborFsBranchRequest>,
) -> ServerResult<(StatusCode, Json<AgentHarborFsBranchInfo>)> {
    // Before `require_agentharborfs_snapshot_access` and before any
    // provisioning: an executor target that cannot be honoured costs the
    // caller nothing.
    let executor_target =
        resolve_branch_executor_target(&state, &tenant_ctx, &team_ctx, &target).await?;
    if let Some(executor_id) = executor_target.as_deref() {
        tracing::info!(
            executor_id,
            org_id = %tenant_ctx.org_id(),
            "creating a branch for an executor target"
        );
    }
    require_agentharborfs_snapshot_access(&state, &tenant_ctx, &request.from_snapshot)?;
    if let Some(session_id) = request.session_id.as_deref() {
        let visible = state
            .session_store
            .get_session_for_tenant(
                session_id,
                &tenant_id_string(&tenant_ctx),
                allow_unscoped_agentharborfs(&state),
            )
            .await?;
        if visible.is_none()
            && !(allow_unscoped_agentharborfs(&state)
                && state.session_store.get_session(session_id).await?.is_none())
        {
            return Err(ServerError::SessionNotFound(session_id.to_string()));
        }
    }
    let create_request = CreateAgentHarborFsBranch {
        from_snapshot: request.from_snapshot,
        session_id: request.session_id,
        name: request.name,
        workspace_path: None,
        org_id: Some(tenant_id_string(&tenant_ctx)),
    };

    // Transport parity (Task-Resource-Management M13 R1+R2, M16 sound bucket):
    // record the branch's cleanup obligation in the resource-intent ledger
    // server-side, against the same DB the reconciler/reaper consumes, BEFORE
    // the branch is allocated. The allocation runs strictly inside the
    // `provision` closure, after the durable intent commit, so a crash between
    // intent-write and allocation leaves a reap-eligible intent (never a silent
    // orphan). The concrete branch id is written back as the resource identity
    // (R2). The obligation is recorded under the AgentHarborFsBranch bucket so the
    // control-transport branch inventory matches + renews it (never a false
    // discharge — see `branch_resource_intent`). It belongs to the requesting
    // organization: every ledger write runs in that org's signed tenant
    // transaction and records it as the intent's owner.
    let store =
        TenantResourceIntentStore::new(crate::resource_ledger::require(&state)?, &tenant_ctx);
    let owner_id = new_branch_owner_id();
    let provider = branch_ledger_provider();

    let branch_slot: Arc<Mutex<Option<AgentHarborFsBranchInfo>>> = Default::default();
    let err_slot: Arc<Mutex<Option<ServerError>>> = Default::default();
    let branch_out = branch_slot.clone();
    let err_out = err_slot.clone();
    let snapshots = state.agentharborfs_snapshots.clone();

    let provisioned =
        provision_branch_intent(&store, &owner_id, provider, move |_intent| async move {
            match snapshots.create_branch(create_request) {
                Ok(branch) => {
                    let id = branch.id.clone();
                    *branch_out.lock().expect("branch slot") = Some(branch);
                    // R2: the AgentHarborFS branch id is the concrete resource handle.
                    Ok(id)
                }
                Err(e) => {
                    // Preserve the original ServerError (status fidelity) across
                    // the ledger's generic error channel.
                    *err_out.lock().expect("err slot") = Some(e);
                    Err(anyhow::anyhow!("branch allocation failed"))
                }
            }
        })
        .await;

    if let Err(ledger_err) = provisioned {
        if let Some(server_err) = err_slot.lock().expect("err slot").take() {
            return Err(server_err);
        }
        return Err(ServerError::Internal(format!(
            "failed to record branch resource intent: {ledger_err}"
        )));
    }

    let branch = branch_slot.lock().expect("branch slot").take().ok_or_else(|| {
        ServerError::Internal("branch allocation did not yield a branch".to_string())
    })?;

    Ok((StatusCode::CREATED, Json(branch)))
}

pub async fn get_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<AgentHarborFsBranchInfo>> {
    require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentharborfs_snapshots.get_branch(&id)?))
}

pub async fn delete_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<DeleteAgentHarborFsBranchResponse>> {
    require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;

    // Transport parity (Task-Resource-Management M13 R2 confirm-before-terminal):
    // if an obligation was recorded server-side for this branch, move its intent
    // to `terminating`, run the delete, and only mark it `terminated` after a
    // server-side list-back (`get_branch` ⇒ NotFound) confirms the branch is
    // gone. A branch with no recorded obligation (created before this wiring, or
    // via a different path) falls back to a plain delete. Only the requesting
    // organization's own obligation is visible.
    let store =
        TenantResourceIntentStore::new(crate::resource_ledger::require(&state)?, &tenant_ctx);
    let provider = branch_ledger_provider();
    let intent = find_branch_intent(&store, provider, &id).await.map_err(|e| {
        ServerError::Internal(format!("failed to read branch resource intent: {e}"))
    })?;

    let Some(intent) = intent else {
        tracing::warn!(target: "ah-rest-server",
            "no resource-intent obligation recorded for branch {id}; deleting without ledger update"
        );
        return Ok(Json(state.agentharborfs_snapshots.delete_branch(&id)?));
    };

    let response_slot: Arc<Mutex<Option<DeleteAgentHarborFsBranchResponse>>> = Default::default();
    let err_slot: Arc<Mutex<Option<ServerError>>> = Default::default();
    let response_out = response_slot.clone();
    let err_out = err_slot.clone();
    let snapshots = state.agentharborfs_snapshots.clone();
    let id_del = id.clone();

    let terminated = terminate_branch_intent(&store, &intent.id, move || async move {
        let response = match snapshots.delete_branch(&id_del) {
            Ok(response) => response,
            Err(e) => {
                *err_out.lock().expect("err slot") = Some(e);
                return Err(anyhow::anyhow!("branch delete failed"));
            }
        };
        *response_out.lock().expect("response slot") = Some(response);
        // List-back: the delete call returning is not evidence; only a
        // server-side lookup that no longer finds the branch confirms it gone.
        let gone = matches!(snapshots.get_branch(&id_del), Err(ServerError::NotFound(_)));
        Ok(gone)
    })
    .await;

    if let Err(ledger_err) = terminated {
        if let Some(server_err) = err_slot.lock().expect("err slot").take() {
            return Err(server_err);
        }
        return Err(ServerError::Internal(format!(
            "failed to confirm branch resource intent terminal: {ledger_err}"
        )));
    }

    let response = response_slot.lock().expect("response slot").take().ok_or_else(|| {
        ServerError::Internal("branch delete did not yield a response".to_string())
    })?;

    Ok(Json(response))
}

pub async fn diff_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<AgentHarborFsBranchDiffResponse>> {
    require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentharborfs_snapshots.diff_branch(&id)?))
}

pub async fn read_branch_file(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path((id, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    let route = authorized_branch_file_route(&state, &tenant_ctx, &id).await?;

    // M15: if the branch is on a remote executor, dispatch the
    // ReadBranchFile RPC over the enrollment QUIC channel. We do the
    // access check before the routing check so a global executor route
    // cannot be used as an IDOR capability for another tenant's branch.
    if let Some(route) = route.as_ref() {
        let scope = crate::executor_presence::PresenceScope::for_request(
            state.config.deployment_mode,
            tenant_ctx.org_id().as_str(),
        );
        if let Some(response) =
            try_dispatch_read_branch_file(&state, &id, &path, route, &scope).await?
        {
            return Ok(response);
        }
    }

    let file = state.agentharborfs_snapshots.read_branch_file(&id, &path)?;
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
    let route = authorized_branch_file_route(&state, &tenant_ctx, &id).await?;

    // M15: dispatch to the executor if the branch lives there.
    if let Some(route) = route.as_ref() {
        let scope = crate::executor_presence::PresenceScope::for_request(
            state.config.deployment_mode,
            tenant_ctx.org_id().as_str(),
        );
        if let Some(response) =
            try_dispatch_write_branch_file(&state, &id, &path, body.as_ref(), route, &scope).await?
        {
            return Ok(response);
        }
    }

    mutation_response(state.agentharborfs_snapshots.write_branch_file(
        &id,
        &path,
        body.to_vec(),
        expected_head_from_headers(&headers)?.as_deref(),
    )?)
}

async fn authorized_branch_file_route(
    state: &AppState,
    tenant_ctx: &TenantContext,
    branch_id: &str,
) -> ServerResult<Option<crate::executor_routing::ExecutorRoute>> {
    let local_access = require_agentharborfs_branch_access(state, tenant_ctx, branch_id);
    let Some(router) = state.executor_session_router.as_ref() else {
        return local_access.map(|()| None);
    };

    if let Some(route) = router.route_branch_for_tenant(tenant_ctx, branch_id).await {
        return Ok(Some(route));
    }

    // A route carrying ownership metadata cannot use the compatibility path:
    // the tenant-aware lookup above is authoritative and a mismatch stays
    // hidden. Metadata-free static routes are accepted only when either the
    // tenant-scoped AgentHarborFS branch or its backing session row proves ownership.
    if router.route_tenant_id(branch_id).await.is_some() {
        return local_access.map(|()| None);
    }
    let legacy_route = router.route_branch(branch_id).await;
    if legacy_route.is_none() {
        return local_access.map(|()| None);
    }
    if local_access.is_ok()
        || crate::handlers::sessions::require_tenant_session_row(state, tenant_ctx, branch_id)
            .await
            .is_ok()
    {
        Ok(legacy_route)
    } else {
        local_access.map(|()| None)
    }
}

/// M15 helper: dispatch `ReadBranchFile` over the executor's QUIC channel
/// when the branch lives on the authorized route, or return `Ok(None)` for the
/// local fallback. Returns the structured `503 executor_unreachable` response
/// when the executor's presence is `Lost`/`Reaped`.
async fn try_dispatch_read_branch_file(
    state: &AppState,
    branch_id: &str,
    path: &str,
    route: &crate::executor_routing::ExecutorRoute,
    scope: &crate::executor_presence::PresenceScope,
) -> ServerResult<Option<Response>> {
    use crate::executor_routing::{DispatchDecision, current_presence, resolve_executor_dispatch};
    let executor_id_for_presence = match route {
        crate::executor_routing::ExecutorRoute::Executor { executor_id, .. } => {
            Some(executor_id.clone())
        }
        crate::executor_routing::ExecutorRoute::Local => None,
    };
    let presence = match executor_id_for_presence.as_deref() {
        Some(id) => current_presence(state.executor_presence.as_ref(), id, scope).await,
        None => None,
    };
    let decision = resolve_executor_dispatch(route, presence.as_ref());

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
            ..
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
    branch_id: &str,
    path: &str,
    body: &[u8],
    route: &crate::executor_routing::ExecutorRoute,
    scope: &crate::executor_presence::PresenceScope,
) -> ServerResult<Option<Response>> {
    use crate::executor_routing::{DispatchDecision, current_presence, resolve_executor_dispatch};
    let executor_id_for_presence = match route {
        crate::executor_routing::ExecutorRoute::Executor { executor_id, .. } => {
            Some(executor_id.clone())
        }
        crate::executor_routing::ExecutorRoute::Local => None,
    };
    let presence = match executor_id_for_presence.as_deref() {
        Some(id) => current_presence(state.executor_presence.as_ref(), id, scope).await,
        None => None,
    };
    let decision = resolve_executor_dispatch(route, presence.as_ref());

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
            ..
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
            // ids live in its own AgentHarborFS). We hand the user a thin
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
    require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;
    mutation_response(state.agentharborfs_snapshots.create_branch_directory(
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
    require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;
    mutation_response(state.agentharborfs_snapshots.delete_branch_path(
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
    require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;
    mutation_response(state.agentharborfs_snapshots.move_branch_path(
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
