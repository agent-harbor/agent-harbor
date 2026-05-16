// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS cross-machine sync REST endpoints.

use crate::{
    error::{ServerError, ServerResult},
    state::AppState,
};
use ah_recorder::AhrSnapshotPayloadReader;
use ah_rest_api_contract::{
    AgentFsBranchStatusResponse, AgentFsManifestQuery, AgentFsManifestResponse,
    AgentFsPrefetchRequest, AgentFsPrefetchResponse, CreateAgentFsImportRequest,
    CreateAgentFsImportResponse, CreateAgentFsShareRequest, CreateAgentFsShareResponse,
    DeleteAgentFsImportResponse, DeleteAgentFsShareResponse,
};
use axum::{
    Json,
    body::Body,
    body::Bytes,
    extract::{Path, Query, State},
    http::{
        HeaderMap, HeaderName, HeaderValue,
        header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, ETAG},
    },
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use url::Url;

#[derive(Debug, Default, Deserialize)]
pub struct AgentFsBlobQuery {
    #[serde(default)]
    token: Option<String>,
}

pub async fn read_blob(
    State(state): State<AppState>,
    Path((algorithm, hash)): Path<(String, String)>,
    Query(query): Query<AgentFsBlobQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(query.token.as_deref(), &headers)? {
        state.agentfs_snapshots.authorize_share_blob(&token, &algorithm, &hash)?;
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
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentFsManifestQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(query.token.as_deref(), &headers)? {
        state.agentfs_snapshots.authorize_share_manifest(&token, "branch", &id)?;
    }
    manifest_response(state.agentfs_snapshots.branch_manifest(&id, &query)?)
}

pub async fn snapshot_manifest(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentFsManifestQuery>,
    headers: HeaderMap,
) -> ServerResult<Response> {
    if let Some(token) = capability_token(query.token.as_deref(), &headers)? {
        state.agentfs_snapshots.authorize_share_manifest(&token, "snapshot", &id)?;
    }
    manifest_response(state.agentfs_snapshots.snapshot_manifest(&id, &query)?)
}

pub async fn branch_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<AgentFsBranchStatusResponse>> {
    Ok(Json(state.agentfs_snapshots.branch_status(&id)?))
}

pub async fn create_import(
    State(state): State<AppState>,
    Json(request): Json<CreateAgentFsImportRequest>,
) -> ServerResult<Json<CreateAgentFsImportResponse>> {
    let snapshots = state.agentfs_snapshots.clone();
    let response =
        tokio::task::spawn_blocking(move || snapshots.create_import(request))
            .await
            .map_err(|err| ServerError::Internal(format!("AgentFS import task failed: {err}")))??;
    Ok(Json(response))
}

pub async fn create_ahr_import(
    State(state): State<AppState>,
    body: Bytes,
) -> ServerResult<Json<CreateAgentFsImportResponse>> {
    let snapshots = state.agentfs_snapshots.clone();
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
        snapshots.create_import_from_ahr_payload(payload)
    })
    .await
    .map_err(|err| ServerError::Internal(format!("AgentFS AHR import task failed: {err}")))??;
    Ok(Json(response))
}

pub async fn delete_import(
    State(state): State<AppState>,
    Path(import_id): Path<String>,
) -> ServerResult<Json<DeleteAgentFsImportResponse>> {
    let snapshots = state.agentfs_snapshots.clone();
    let response = tokio::task::spawn_blocking(move || snapshots.delete_import(&import_id))
        .await
        .map_err(|err| {
            ServerError::Internal(format!("AgentFS import delete task failed: {err}"))
        })??;
    Ok(Json(response))
}

pub async fn create_share(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateAgentFsShareRequest>,
) -> ServerResult<Json<CreateAgentFsShareResponse>> {
    let public_base_url = public_base_url_from_headers(&headers)?;
    Ok(Json(
        state.agentfs_snapshots.create_share(request, &public_base_url)?,
    ))
}

pub async fn delete_share(
    State(state): State<AppState>,
    Path(token_id): Path<String>,
) -> ServerResult<Json<DeleteAgentFsShareResponse>> {
    Ok(Json(state.agentfs_snapshots.revoke_share(&token_id)?))
}

pub async fn prefetch_branch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<AgentFsPrefetchRequest>,
) -> ServerResult<Json<AgentFsPrefetchResponse>> {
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

fn capability_token(
    query_token: Option<&str>,
    headers: &HeaderMap,
) -> ServerResult<Option<String>> {
    if let Some(token) = query_token.filter(|token| !token.is_empty()) {
        return Ok(Some(token.to_string()));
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
    Ok(Some(token.to_string()))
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
