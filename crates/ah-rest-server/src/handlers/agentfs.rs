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
    CreateAgentFsImportResponse, DeleteAgentFsImportResponse,
};
use axum::{
    Json,
    body::Body,
    body::Bytes,
    extract::{Path, Query, State},
    http::{
        HeaderName, HeaderValue,
        header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG},
    },
    response::{IntoResponse, Response},
};

pub async fn read_blob(
    State(state): State<AppState>,
    Path((algorithm, hash)): Path<(String, String)>,
) -> ServerResult<Response> {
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
) -> ServerResult<Response> {
    manifest_response(state.agentfs_snapshots.branch_manifest(&id, &query)?)
}

pub async fn snapshot_manifest(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AgentFsManifestQuery>,
) -> ServerResult<Response> {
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
