// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/api/v1/cloud/sessions/attach` and `/detach`: attach live event capture
//! to an existing remote cloud session by id or URL, or stop it
//! (`specs/Cloud-Session-Event-Capture.md` CACP-AREQ2, CACP-D2, CACP-D3).
//!
//! An attach answers the Agent Harbor session whose ordinary event routes
//! (`GET /api/v1/sessions/{id}/events` live, `/events/history` replay) carry
//! the capture; attaching the same remote session again joins the running
//! capture instead of starting a second observer. A detach stops the local
//! observer only: the remote session keeps running.
//!
//! The routes take the server's normal authentication; the attached session
//! belongs to the caller's organization.

use std::sync::Arc;

use ah_cloud_sessions::capture::AttachSpec;
use ah_local_db::TenantContext;
use axum::{Extension, Json, extract::State};
use serde::{Deserialize, Serialize};

use crate::cloud_capture::{AttachError, AttachOutcome, StoreSink};
use crate::{ServerResult, error::ServerError, state::AppState};

/// `POST /api/v1/cloud/sessions/attach`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachResponse {
    #[serde(flatten)]
    pub outcome: AttachOutcome,
    /// The live SSE stream of the session.
    pub events_url: String,
    /// The session's recorded history.
    pub history_url: String,
}

/// `POST /api/v1/cloud/sessions/detach`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetachResponse {
    /// Whether a capture of the session was attached (and is now stopped).
    pub detached: bool,
    /// Always `false`: a detach never stops the remote session.
    pub remote_session_stopped: bool,
}

/// Attach live capture to an existing remote session (CACP-AREQ2).
pub async fn attach_cloud_session(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(spec): Json<AttachSpec>,
) -> ServerResult<Json<AttachResponse>> {
    let target = spec.resolve().map_err(|error| ServerError::BadRequest(error.to_string()))?;
    let sink = Arc::new(StoreSink::new(
        state.session_store.clone(),
        state.config.recordings_dir.clone(),
        tenant.org_id().as_str(),
    ));
    let outcome = state.cloud_capture.attach(target, sink).await.map_err(|error| match error {
        AttachError::Unsupported(_) => ServerError::NotImplemented(error.to_string()),
        AttachError::Session(_) => ServerError::Internal(error.to_string()),
    })?;
    let id = &outcome.session_id;
    Ok(Json(AttachResponse {
        events_url: format!("/api/v1/sessions/{id}/events"),
        history_url: format!("/api/v1/sessions/{id}/events/history"),
        outcome,
    }))
}

/// Stop the local capture of a remote session; the remote session is left
/// running.
pub async fn detach_cloud_session(
    Extension(_tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(spec): Json<AttachSpec>,
) -> ServerResult<Json<DetachResponse>> {
    let target = spec.resolve().map_err(|error| ServerError::BadRequest(error.to_string()))?;
    let detached = state.cloud_capture.detach(target.service, &target.external_session_id).await;
    Ok(Json(DetachResponse {
        detached,
        remote_session_stopped: false,
    }))
}
