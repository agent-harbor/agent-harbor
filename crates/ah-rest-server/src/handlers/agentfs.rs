// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS cross-machine sync REST endpoints.

use crate::{
    agentfs_snapshots::AgentFsAhrExport,
    config::DeploymentMode,
    error::{ServerError, ServerResult},
    state::AppState,
};
use ah_local_db::TenantContext;
use ah_recorder::AhrSnapshotPayloadReader;
use ah_rest_api_contract::{
    AgentFsAhrExportQuery, AgentFsBranchStatusResponse, AgentFsManifestQuery,
    AgentFsManifestResponse, AgentFsPrefetchRequest, AgentFsPrefetchResponse,
    CreateAgentFsImportRequest, CreateAgentFsImportResponse, CreateAgentFsShareRequest,
    CreateAgentFsShareResponse, DeleteAgentFsImportResponse, DeleteAgentFsShareResponse,
};
use axum::{
    Json,
    body::Body,
    body::Bytes,
    extract::{Path, Query, State},
    http::{
        HeaderMap, HeaderName, HeaderValue,
        header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, ETAG},
    },
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use url::Url;

const AHR_CONTENT_TYPE: &str = "application/vnd.ah.ahr";

#[derive(Debug, Default, Deserialize)]
pub struct AgentFsBlobQuery {
    #[serde(default)]
    token: Option<String>,
}

pub async fn read_blob(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path((algorithm, hash)): Path<(String, String)>,
    Query(query): Query<AgentFsBlobQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentfs(&state),
    )? {
        state.agentfs_snapshots.authorize_share_blob(&token, &algorithm, &hash)?;
    } else {
        require_agentfs_blob_access(&state, &tenant_ctx, &algorithm, &hash)?;
    }
    let blob = state.agentfs_snapshots.read_blob(&algorithm, &hash)?;
    let content_length = blob.bytes.len();
    let mut response = Body::from(blob.bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&content_length.to_string()).map_err(|err| {
            ServerError::Internal(format!("invalid AgentFS blob content length: {err}"))
        })?,
    );
    headers.insert(
        HeaderName::from_static("x-ah-agentfs-algorithm"),
        HeaderValue::from_str(&blob.algorithm).map_err(|err| {
            ServerError::Internal(format!("invalid AgentFS blob algorithm header: {err}"))
        })?,
    );
    headers.insert(
        HeaderName::from_static("x-ah-agentfs-hash"),
        HeaderValue::from_str(&blob.hash).map_err(|err| {
            ServerError::Internal(format!("invalid AgentFS blob hash header: {err}"))
        })?,
    );
    Ok(response)
}

pub async fn branch_manifest(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentFsManifestQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentfs(&state),
    )? {
        state.agentfs_snapshots.authorize_share_manifest(&token, "branch", &id)?;
    } else {
        require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    }
    manifest_response(state.agentfs_snapshots.branch_manifest(&id, &query)?)
}

pub async fn snapshot_manifest(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentFsManifestQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentfs(&state),
    )? {
        state.agentfs_snapshots.authorize_share_manifest(&token, "snapshot", &id)?;
    } else {
        require_agentfs_snapshot_access(&state, &tenant_ctx, &id)?;
    }
    manifest_response(state.agentfs_snapshots.snapshot_manifest(&id, &query)?)
}

pub async fn branch_ahr(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentFsAhrExportQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentfs(&state),
    )? {
        state.agentfs_snapshots.authorize_share_manifest(&token, "branch", &id)?;
    } else {
        require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    }
    let include_snapshot = query.include_snapshot_mode();
    let snapshots = state.agentfs_snapshots.clone();
    let export =
        tokio::task::spawn_blocking(move || snapshots.export_branch_ahr(&id, include_snapshot))
            .await
            .map_err(|err| {
                ServerError::Internal(format!("AgentFS branch AHR export failed: {err}"))
            })??;
    ahr_response(export)
}

pub async fn snapshot_ahr(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentFsAhrExportQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentfs(&state),
    )? {
        state.agentfs_snapshots.authorize_share_manifest(&token, "snapshot", &id)?;
    } else {
        require_agentfs_snapshot_access(&state, &tenant_ctx, &id)?;
    }
    let include_snapshot = query.include_snapshot_mode();
    let snapshots = state.agentfs_snapshots.clone();
    let export =
        tokio::task::spawn_blocking(move || snapshots.export_snapshot_ahr(&id, include_snapshot))
            .await
            .map_err(|err| {
                ServerError::Internal(format!("AgentFS snapshot AHR export failed: {err}"))
            })??;
    ahr_response(export)
}

pub async fn branch_status(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<AgentFsBranchStatusResponse>> {
    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentfs_snapshots.branch_status(&id)?))
}

pub async fn create_import(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateAgentFsImportRequest>,
) -> ServerResult<Json<CreateAgentFsImportResponse>> {
    let snapshots = state.agentfs_snapshots.clone();
    let tenant_id = (!allow_unscoped_agentfs(&state)).then(|| tenant_id_string(&tenant_ctx));
    let allow_token_in_url = allow_unscoped_agentfs(&state);
    let response = tokio::task::spawn_blocking(move || {
        snapshots.create_import(request, tenant_id, allow_token_in_url)
    })
    .await
    .map_err(|err| ServerError::Internal(format!("AgentFS import task failed: {err}")))??;
    Ok(Json(response))
}

pub async fn create_ahr_import(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    body: Bytes,
) -> ServerResult<Json<CreateAgentFsImportResponse>> {
    let snapshots = state.agentfs_snapshots.clone();
    let tenant_id = (!allow_unscoped_agentfs(&state)).then(|| tenant_id_string(&tenant_ctx));
    let response = tokio::task::spawn_blocking(move || {
        let temp = tempfile::NamedTempFile::new().map_err(|err| {
            ServerError::Internal(format!("failed to create temporary AHR import file: {err}"))
        })?;
        std::fs::write(temp.path(), &body).map_err(|err| {
            ServerError::Internal(format!("failed to stage AHR import upload: {err}"))
        })?;
        let payload = AhrSnapshotPayloadReader::new(temp.path())
            .read_payload()
            .map_err(|err| ServerError::BadRequest(format!("failed to read AHR payload: {err}")))?
            .ok_or_else(|| {
                ServerError::BadRequest(
                    "AHR file does not contain a SNAPSHOT_MANIFEST payload".to_string(),
                )
            })?;
        snapshots.create_import_from_ahr_payload(payload, tenant_id)
    })
    .await
    .map_err(|err| ServerError::Internal(format!("AgentFS AHR import task failed: {err}")))??;
    Ok(Json(response))
}

pub async fn delete_import(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(import_id): Path<String>,
) -> ServerResult<Json<DeleteAgentFsImportResponse>> {
    let snapshots = state.agentfs_snapshots.clone();
    let tenant_id = tenant_id_string(&tenant_ctx);
    let allow_unscoped = allow_unscoped_agentfs(&state);
    let response = tokio::task::spawn_blocking(move || {
        snapshots.delete_import(&import_id, &tenant_id, allow_unscoped)
    })
    .await
    .map_err(|err| ServerError::Internal(format!("AgentFS import delete task failed: {err}")))??;
    Ok(Json(response))
}

pub async fn create_share(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateAgentFsShareRequest>,
) -> ServerResult<Json<CreateAgentFsShareResponse>> {
    match request.scope.trim() {
        "branch" => require_agentfs_branch_access(&state, &tenant_ctx, request.identifier.trim())?,
        "snapshot" => {
            require_agentfs_snapshot_access(&state, &tenant_ctx, request.identifier.trim())?
        }
        _ => {}
    }
    let public_base_url = public_base_url_from_headers(&headers)?;
    let tenant_id = (!allow_unscoped_agentfs(&state)).then(|| tenant_id_string(&tenant_ctx));
    let include_bearer_token_in_url = allow_unscoped_agentfs(&state);
    Ok(Json(state.agentfs_snapshots.create_share(
        request,
        &public_base_url,
        tenant_id,
        include_bearer_token_in_url,
    )?))
}

pub async fn delete_share(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(token_id): Path<String>,
) -> ServerResult<Json<DeleteAgentFsShareResponse>> {
    Ok(Json(state.agentfs_snapshots.revoke_share(
        &token_id,
        &tenant_id_string(&tenant_ctx),
        allow_unscoped_agentfs(&state),
    )?))
}

pub async fn prefetch_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<AgentFsPrefetchRequest>,
) -> ServerResult<Json<AgentFsPrefetchResponse>> {
    require_agentfs_branch_access(&state, &tenant_ctx, &id)?;
    let snapshots = state.agentfs_snapshots.clone();
    let response = tokio::task::spawn_blocking(move || snapshots.prefetch_branch(&id, &request))
        .await
        .map_err(|err| ServerError::Internal(format!("AgentFS prefetch task failed: {err}")))??;
    Ok(Json(response))
}

fn manifest_response(manifest: AgentFsManifestResponse) -> ServerResult<Response> {
    let manifest_hash = manifest.manifest_hash.clone();
    let mut response = Json(manifest).into_response();
    response.headers_mut().insert(
        ETAG,
        HeaderValue::from_str(&manifest_hash)
            .map_err(|err| ServerError::Internal(format!("invalid AgentFS ETag: {err}")))?,
    );
    Ok(response)
}

fn ahr_response(export: AgentFsAhrExport) -> ServerResult<Response> {
    let content_length = export.bytes.len();
    let mut response = Body::from(export.bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(AHR_CONTENT_TYPE));
    headers.insert(CONTENT_ENCODING, HeaderValue::from_static("identity"));
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&content_length.to_string()).map_err(|err| {
            ServerError::Internal(format!("invalid AgentFS AHR content length: {err}"))
        })?,
    );
    headers.insert(
        ETAG,
        HeaderValue::from_str(&export.manifest_hash)
            .map_err(|err| ServerError::Internal(format!("invalid AgentFS AHR ETag: {err}")))?,
    );
    insert_header(headers, "x-ah-agentfs-source-kind", &export.source_kind)?;
    insert_header(headers, "x-ah-agentfs-source-id", &export.source_id)?;
    insert_header(headers, "x-ah-agentfs-snapshot-id", &export.snapshot_id)?;
    insert_header(headers, "x-ah-agentfs-manifest-hash", &export.manifest_hash)?;
    insert_header(
        headers,
        "x-ah-agentfs-include-snapshot",
        export.include_snapshot.as_str(),
    )?;
    insert_header(
        headers,
        "x-ah-agentfs-carried-blobs",
        &export.carried_blobs.to_string(),
    )?;
    insert_header(
        headers,
        "x-ah-agentfs-carried-bytes",
        &export.carried_bytes.to_string(),
    )?;
    Ok(response)
}

fn insert_header(headers: &mut HeaderMap, name: &'static str, value: &str) -> ServerResult<()> {
    headers.insert(
        HeaderName::from_static(name),
        HeaderValue::from_str(value)
            .map_err(|err| ServerError::Internal(format!("invalid AgentFS AHR header: {err}")))?,
    );
    Ok(())
}

fn capability_token(
    query_token: Option<&str>,
    headers: &HeaderMap,
    allow_query_token: bool,
) -> ServerResult<Option<String>> {
    if allow_query_token {
        if let Some(token) = query_token.filter(|token| !token.is_empty()) {
            return Ok(Some(token.to_string()));
        }
    }
    let Some(value) = headers.get(AUTHORIZATION) else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| ServerError::Forbidden("invalid Authorization header".to_string()))?;
    let Some(token) = value.strip_prefix("Bearer ") else {
        return Ok(None);
    };
    let token = token.trim();
    if token.is_empty() {
        return Err(ServerError::Forbidden(
            "empty AgentFS share bearer token".to_string(),
        ));
    }
    if !token.starts_with("ahct_") {
        return Ok(None);
    }
    Ok(Some(token.to_string()))
}

pub(crate) fn tenant_id_string(tenant_ctx: &TenantContext) -> String {
    tenant_ctx.tenant_id().as_ref().to_string()
}

pub(crate) fn allow_unscoped_agentfs(state: &AppState) -> bool {
    matches!(state.config.deployment_mode, DeploymentMode::SingleUser)
}

pub(crate) fn require_agentfs_snapshot_access(
    state: &AppState,
    tenant_ctx: &TenantContext,
    snapshot_id: &str,
) -> ServerResult<()> {
    let tenant_id = tenant_id_string(tenant_ctx);
    let owner = state.agentfs_snapshots.snapshot_tenant_id(snapshot_id)?;
    if agentfs_owner_visible(owner.as_deref(), &tenant_id, allow_unscoped_agentfs(state)) {
        Ok(())
    } else {
        Err(ServerError::NotFound(format!(
            "snapshot '{}' not found",
            snapshot_id
        )))
    }
}

pub(crate) fn require_agentfs_branch_access(
    state: &AppState,
    tenant_ctx: &TenantContext,
    branch_id: &str,
) -> ServerResult<()> {
    let tenant_id = tenant_id_string(tenant_ctx);
    let owner = state.agentfs_snapshots.branch_tenant_id(branch_id)?;
    if agentfs_owner_visible(owner.as_deref(), &tenant_id, allow_unscoped_agentfs(state)) {
        Ok(())
    } else {
        Err(ServerError::NotFound(format!(
            "branch '{}' not found",
            branch_id
        )))
    }
}

pub(crate) fn require_agentfs_branch_reference_access(
    state: &AppState,
    tenant_ctx: &TenantContext,
    branch_id: &str,
) -> ServerResult<()> {
    let tenant_id = tenant_id_string(tenant_ctx);
    match state.agentfs_snapshots.branch_tenant_id(branch_id) {
        Ok(owner)
            if agentfs_owner_visible(
                owner.as_deref(),
                &tenant_id,
                allow_unscoped_agentfs(state),
            ) =>
        {
            Ok(())
        }
        Ok(_) => Err(ServerError::NotFound(format!(
            "branch '{}' not found",
            branch_id
        ))),
        Err(ServerError::NotFound(_)) if allow_unscoped_agentfs(state) => Ok(()),
        Err(err) => Err(err),
    }
}

fn require_agentfs_blob_access(
    state: &AppState,
    tenant_ctx: &TenantContext,
    algorithm: &str,
    hash: &str,
) -> ServerResult<()> {
    if algorithm != "b3" {
        return Err(ServerError::BadRequest(format!(
            "unsupported AgentFS blob algorithm '{algorithm}'"
        )));
    }
    if !is_valid_b3_hash(hash) {
        return Err(ServerError::BadRequest(format!(
            "invalid AgentFS b3 blob hash '{hash}'"
        )));
    }
    let tenant_id = tenant_id_string(tenant_ctx);
    if state.agentfs_snapshots.blob_visible_to_tenant(
        algorithm,
        hash,
        &tenant_id,
        allow_unscoped_agentfs(state),
    )? {
        Ok(())
    } else {
        Err(ServerError::NotFound(format!(
            "AgentFS blob '{}' not found",
            hash
        )))
    }
}

fn is_valid_b3_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn agentfs_owner_visible(owner: Option<&str>, tenant_id: &str, allow_unscoped: bool) -> bool {
    match owner {
        Some(owner) => owner == tenant_id,
        None => allow_unscoped,
    }
}

fn public_base_url_from_headers(headers: &HeaderMap) -> ServerResult<Url> {
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get("host"))
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ServerError::BadRequest("Host header is required".to_string()))?;
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("http");
    Url::parse(&format!("{scheme}://{host}"))
        .map_err(|err| ServerError::BadRequest(format!("invalid public base URL: {err}")))
}
