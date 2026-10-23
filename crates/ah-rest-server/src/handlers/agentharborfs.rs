// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS cross-machine sync REST endpoints.

use crate::{
    agentharborfs_snapshots::AgentHarborFsAhrExport,
    config::DeploymentMode,
    error::{ServerError, ServerResult},
    state::AppState,
};
use ah_local_db::TenantContext;
use ah_recorder::AhrSnapshotPayloadReader;
use ah_rest_api_contract::{
    AgentHarborFsAhrExportQuery, AgentHarborFsBranchStatusResponse, AgentHarborFsManifestQuery,
    AgentHarborFsManifestResponse, AgentHarborFsPrefetchRequest, AgentHarborFsPrefetchResponse,
    CreateAgentHarborFsImportRequest, CreateAgentHarborFsImportResponse,
    CreateAgentHarborFsShareRequest, CreateAgentHarborFsShareResponse,
    DeleteAgentHarborFsImportResponse, DeleteAgentHarborFsShareResponse,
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
pub struct AgentHarborFsBlobQuery {
    #[serde(default)]
    token: Option<String>,
    /// The snapshot the blob is read from. A hosted session's snapshot is held
    /// by its executor, which releases a blob only from a snapshot that
    /// contains it; the hosted server holds no content to read by hash alone.
    #[serde(default)]
    snapshot: Option<String>,
}

pub async fn read_blob(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path((algorithm, hash)): Path<(String, String)>,
    Query(query): Query<AgentHarborFsBlobQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentharborfs(&state),
    )? {
        state.agentharborfs_snapshots.authorize_share_blob(&token, &algorithm, &hash)?;
    } else if let Some(located) = match query.snapshot.as_deref() {
        Some(snapshot_id) if crate::hosted_workspace::served_by_executors(&state) => {
            crate::handlers::sessions::locate_executor_snapshot(&state, &tenant_ctx, snapshot_id)
                .await?
                .map(|located| (snapshot_id.to_string(), located))
        }
        _ => None,
    } {
        let (snapshot_id, located) = located;
        let bytes = located.workspace.snapshot_blob(&snapshot_id, &algorithm, &hash).await?;
        return blob_response(bytes, &algorithm, &hash);
    } else {
        require_agentharborfs_blob_access(&state, &tenant_ctx, &algorithm, &hash).map_err(
            |err| match err {
                // A hosted session's snapshot content is held by its executor,
                // never by this server: such a blob is read with the snapshot
                // that contains it, because its hash alone is not a capability
                // (`specs/Hosted-Tenant-Isolation.md` design rule 12).
                ServerError::NotFound(detail)
                    if crate::hosted_workspace::served_by_executors(&state) =>
                {
                    ServerError::NotFound(format!(
                        "{detail}; a blob of a hosted session's snapshot is held by its \
                         executor and is read with that snapshot (?snapshot={{id}})"
                    ))
                }
                other => other,
            },
        )?;
    }
    let blob = state.agentharborfs_snapshots.read_blob(&algorithm, &hash)?;
    blob_response(blob.bytes, &blob.algorithm, &blob.hash)
}

/// The response of a blob read: its bytes, and the algorithm and hash that
/// name it.
fn blob_response(bytes: Vec<u8>, algorithm: &str, hash: &str) -> ServerResult<Response> {
    let content_length = bytes.len();
    let mut response = Body::from(bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&content_length.to_string()).map_err(|err| {
            ServerError::Internal(format!("invalid AgentHarborFS blob content length: {err}"))
        })?,
    );
    headers.insert(
        HeaderName::from_static("x-ah-agentharborfs-algorithm"),
        HeaderValue::from_str(algorithm).map_err(|err| {
            ServerError::Internal(format!(
                "invalid AgentHarborFS blob algorithm header: {err}"
            ))
        })?,
    );
    headers.insert(
        HeaderName::from_static("x-ah-agentharborfs-hash"),
        HeaderValue::from_str(hash).map_err(|err| {
            ServerError::Internal(format!("invalid AgentHarborFS blob hash header: {err}"))
        })?,
    );
    Ok(response)
}

pub async fn branch_manifest(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentHarborFsManifestQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentharborfs(&state),
    )? {
        state.agentharborfs_snapshots.authorize_share_manifest(&token, "branch", &id)?;
    } else {
        require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;
    }
    manifest_response(state.agentharborfs_snapshots.branch_manifest(&id, &query)?)
}

pub async fn snapshot_manifest(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentHarborFsManifestQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentharborfs(&state),
    )? {
        state
            .agentharborfs_snapshots
            .authorize_share_manifest(&token, "snapshot", &id)?;
    } else {
        if crate::hosted_workspace::served_by_executors(&state) {
            // A hosted session's snapshot is held by its executor.
            if let Some(located) =
                crate::handlers::sessions::locate_executor_snapshot(&state, &tenant_ctx, &id)
                    .await?
            {
                let query_json = serde_json::to_string(&AgentHarborFsManifestQuery {
                    token: None,
                    ..query
                })
                .map_err(|err| {
                    ServerError::Internal(format!("failed to encode a manifest query: {err}"))
                })?;
                let manifest: AgentHarborFsManifestResponse = located
                    .workspace
                    .call_json(ah_executor_control_proto::WorkspaceOp::SnapshotManifest {
                        snapshot_id: id,
                        query_json,
                    })
                    .await?;
                return manifest_response(manifest);
            }
        }
        require_agentharborfs_snapshot_access(&state, &tenant_ctx, &id)?;
    }
    manifest_response(state.agentharborfs_snapshots.snapshot_manifest(&id, &query)?)
}

pub async fn branch_ahr(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentHarborFsAhrExportQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentharborfs(&state),
    )? {
        state.agentharborfs_snapshots.authorize_share_manifest(&token, "branch", &id)?;
    } else {
        require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;
    }
    let include_snapshot = query.include_snapshot_mode();
    let snapshots = state.agentharborfs_snapshots.clone();
    let export =
        tokio::task::spawn_blocking(move || snapshots.export_branch_ahr(&id, include_snapshot))
            .await
            .map_err(|err| {
                ServerError::Internal(format!("AgentHarborFS branch AHR export failed: {err}"))
            })??;
    ahr_response(export)
}

pub async fn snapshot_ahr(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentHarborFsAhrExportQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(
        query.token.as_deref(),
        &headers,
        allow_unscoped_agentharborfs(&state),
    )? {
        state
            .agentharborfs_snapshots
            .authorize_share_manifest(&token, "snapshot", &id)?;
    } else {
        require_agentharborfs_snapshot_access(&state, &tenant_ctx, &id)?;
    }
    let include_snapshot = query.include_snapshot_mode();
    let snapshots = state.agentharborfs_snapshots.clone();
    let export =
        tokio::task::spawn_blocking(move || snapshots.export_snapshot_ahr(&id, include_snapshot))
            .await
            .map_err(|err| {
                ServerError::Internal(format!("AgentHarborFS snapshot AHR export failed: {err}"))
            })??;
    ahr_response(export)
}

pub async fn branch_status(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<AgentHarborFsBranchStatusResponse>> {
    require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentharborfs_snapshots.branch_status(&id)?))
}

pub async fn create_import(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateAgentHarborFsImportRequest>,
) -> ServerResult<Json<CreateAgentHarborFsImportResponse>> {
    let snapshots = state.agentharborfs_snapshots.clone();
    let org_id = (!allow_unscoped_agentharborfs(&state)).then(|| tenant_id_string(&tenant_ctx));
    let allow_token_in_url = allow_unscoped_agentharborfs(&state);
    let response = tokio::task::spawn_blocking(move || {
        snapshots.create_import(request, org_id, allow_token_in_url)
    })
    .await
    .map_err(|err| ServerError::Internal(format!("AgentHarborFS import task failed: {err}")))??;
    Ok(Json(response))
}

pub async fn create_ahr_import(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    body: Bytes,
) -> ServerResult<Json<CreateAgentHarborFsImportResponse>> {
    let snapshots = state.agentharborfs_snapshots.clone();
    let org_id = (!allow_unscoped_agentharborfs(&state)).then(|| tenant_id_string(&tenant_ctx));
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
        snapshots.create_import_from_ahr_payload(payload, org_id)
    })
    .await
    .map_err(|err| {
        ServerError::Internal(format!("AgentHarborFS AHR import task failed: {err}"))
    })??;
    Ok(Json(response))
}

pub async fn delete_import(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(import_id): Path<String>,
) -> ServerResult<Json<DeleteAgentHarborFsImportResponse>> {
    let snapshots = state.agentharborfs_snapshots.clone();
    let org_id = tenant_id_string(&tenant_ctx);
    let allow_unscoped = allow_unscoped_agentharborfs(&state);
    let response = tokio::task::spawn_blocking(move || {
        snapshots.delete_import(&import_id, &org_id, allow_unscoped)
    })
    .await
    .map_err(|err| {
        ServerError::Internal(format!("AgentHarborFS import delete task failed: {err}"))
    })??;
    Ok(Json(response))
}

pub async fn create_share(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateAgentHarborFsShareRequest>,
) -> ServerResult<Json<CreateAgentHarborFsShareResponse>> {
    match request.scope.trim() {
        "branch" => {
            require_agentharborfs_branch_access(&state, &tenant_ctx, request.identifier.trim())?
        }
        "snapshot" => {
            require_agentharborfs_snapshot_access(&state, &tenant_ctx, request.identifier.trim())?
        }
        _ => {}
    }
    let public_base_url = public_base_url_from_headers(&headers)?;
    let org_id = (!allow_unscoped_agentharborfs(&state)).then(|| tenant_id_string(&tenant_ctx));
    let include_bearer_token_in_url = allow_unscoped_agentharborfs(&state);
    Ok(Json(state.agentharborfs_snapshots.create_share(
        request,
        &public_base_url,
        org_id,
        include_bearer_token_in_url,
    )?))
}

pub async fn delete_share(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(token_id): Path<String>,
) -> ServerResult<Json<DeleteAgentHarborFsShareResponse>> {
    Ok(Json(state.agentharborfs_snapshots.revoke_share(
        &token_id,
        &tenant_id_string(&tenant_ctx),
        allow_unscoped_agentharborfs(&state),
    )?))
}

pub async fn prefetch_branch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<AgentHarborFsPrefetchRequest>,
) -> ServerResult<Json<AgentHarborFsPrefetchResponse>> {
    require_agentharborfs_branch_access(&state, &tenant_ctx, &id)?;
    let snapshots = state.agentharborfs_snapshots.clone();
    let response = tokio::task::spawn_blocking(move || snapshots.prefetch_branch(&id, &request))
        .await
        .map_err(|err| {
            ServerError::Internal(format!("AgentHarborFS prefetch task failed: {err}"))
        })??;
    Ok(Json(response))
}

fn manifest_response(manifest: AgentHarborFsManifestResponse) -> ServerResult<Response> {
    let manifest_hash = manifest.manifest_hash.clone();
    let mut response = Json(manifest).into_response();
    response.headers_mut().insert(
        ETAG,
        HeaderValue::from_str(&manifest_hash)
            .map_err(|err| ServerError::Internal(format!("invalid AgentHarborFS ETag: {err}")))?,
    );
    Ok(response)
}

fn ahr_response(export: AgentHarborFsAhrExport) -> ServerResult<Response> {
    let content_length = export.bytes.len();
    let mut response = Body::from(export.bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(AHR_CONTENT_TYPE));
    headers.insert(CONTENT_ENCODING, HeaderValue::from_static("identity"));
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&content_length.to_string()).map_err(|err| {
            ServerError::Internal(format!("invalid AgentHarborFS AHR content length: {err}"))
        })?,
    );
    headers.insert(
        ETAG,
        HeaderValue::from_str(&export.manifest_hash).map_err(|err| {
            ServerError::Internal(format!("invalid AgentHarborFS AHR ETag: {err}"))
        })?,
    );
    insert_header(
        headers,
        "x-ah-agentharborfs-source-kind",
        &export.source_kind,
    )?;
    insert_header(headers, "x-ah-agentharborfs-source-id", &export.source_id)?;
    insert_header(
        headers,
        "x-ah-agentharborfs-snapshot-id",
        &export.snapshot_id,
    )?;
    insert_header(
        headers,
        "x-ah-agentharborfs-manifest-hash",
        &export.manifest_hash,
    )?;
    insert_header(
        headers,
        "x-ah-agentharborfs-include-snapshot",
        export.include_snapshot.as_str(),
    )?;
    insert_header(
        headers,
        "x-ah-agentharborfs-carried-blobs",
        &export.carried_blobs.to_string(),
    )?;
    insert_header(
        headers,
        "x-ah-agentharborfs-carried-bytes",
        &export.carried_bytes.to_string(),
    )?;
    Ok(response)
}

fn insert_header(headers: &mut HeaderMap, name: &'static str, value: &str) -> ServerResult<()> {
    headers.insert(
        HeaderName::from_static(name),
        HeaderValue::from_str(value).map_err(|err| {
            ServerError::Internal(format!("invalid AgentHarborFS AHR header: {err}"))
        })?,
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
            "empty AgentHarborFS share bearer token".to_string(),
        ));
    }
    if !token.starts_with("ahct_") {
        return Ok(None);
    }
    Ok(Some(token.to_string()))
}

pub(crate) fn tenant_id_string(tenant_ctx: &TenantContext) -> String {
    tenant_ctx.org_id().as_ref().to_string()
}

pub(crate) fn allow_unscoped_agentharborfs(state: &AppState) -> bool {
    matches!(state.config.deployment_mode, DeploymentMode::SingleUser)
}

pub(crate) fn require_agentharborfs_snapshot_access(
    state: &AppState,
    tenant_ctx: &TenantContext,
    snapshot_id: &str,
) -> ServerResult<()> {
    let org_id = tenant_id_string(tenant_ctx);
    let owner = state.agentharborfs_snapshots.snapshot_tenant_id(snapshot_id)?;
    if agentharborfs_owner_visible(
        owner.as_deref(),
        &org_id,
        allow_unscoped_agentharborfs(state),
    ) {
        Ok(())
    } else {
        Err(ServerError::NotFound(format!(
            "snapshot '{}' not found",
            snapshot_id
        )))
    }
}

pub(crate) fn require_agentharborfs_branch_access(
    state: &AppState,
    tenant_ctx: &TenantContext,
    branch_id: &str,
) -> ServerResult<()> {
    let org_id = tenant_id_string(tenant_ctx);
    let owner = state.agentharborfs_snapshots.branch_tenant_id(branch_id)?;
    if agentharborfs_owner_visible(
        owner.as_deref(),
        &org_id,
        allow_unscoped_agentharborfs(state),
    ) {
        Ok(())
    } else {
        Err(ServerError::NotFound(format!(
            "branch '{}' not found",
            branch_id
        )))
    }
}

pub(crate) fn require_agentharborfs_branch_reference_access(
    state: &AppState,
    tenant_ctx: &TenantContext,
    branch_id: &str,
) -> ServerResult<()> {
    let org_id = tenant_id_string(tenant_ctx);
    match state.agentharborfs_snapshots.branch_tenant_id(branch_id) {
        Ok(owner)
            if agentharborfs_owner_visible(
                owner.as_deref(),
                &org_id,
                allow_unscoped_agentharborfs(state),
            ) =>
        {
            Ok(())
        }
        Ok(_) => Err(ServerError::NotFound(format!(
            "branch '{}' not found",
            branch_id
        ))),
        Err(ServerError::NotFound(_)) if allow_unscoped_agentharborfs(state) => Ok(()),
        Err(err) => Err(err),
    }
}

fn require_agentharborfs_blob_access(
    state: &AppState,
    tenant_ctx: &TenantContext,
    algorithm: &str,
    hash: &str,
) -> ServerResult<()> {
    if algorithm != "b3" {
        return Err(ServerError::BadRequest(format!(
            "unsupported AgentHarborFS blob algorithm '{algorithm}'"
        )));
    }
    if !is_valid_b3_hash(hash) {
        return Err(ServerError::BadRequest(format!(
            "invalid AgentHarborFS b3 blob hash '{hash}'"
        )));
    }
    let org_id = tenant_id_string(tenant_ctx);
    if state.agentharborfs_snapshots.blob_visible_to_tenant(
        algorithm,
        hash,
        &org_id,
        allow_unscoped_agentharborfs(state),
    )? {
        Ok(())
    } else {
        Err(ServerError::NotFound(format!(
            "AgentHarborFS blob '{}' not found",
            hash
        )))
    }
}

fn is_valid_b3_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn agentharborfs_owner_visible(owner: Option<&str>, org_id: &str, allow_unscoped: bool) -> bool {
    match owner {
        Some(owner) => owner == org_id,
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
