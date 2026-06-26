// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delta application endpoint.
//!
//! Provides a REST endpoint for receiving and applying workspace deltas
//! inside a container or VM. The host computes a [`WorkspaceDelta`] capturing
//! all changes (committed, staged, unstaged, untracked, binary files) and
//! POSTs it to this endpoint. The endpoint applies the delta locally using the
//! same `ah-workspace-delta` code path as local delta application.
//!
//! # Endpoint
//!
//! `POST /api/v1/delta/apply`
//!
//! # Flow
//!
//! 1. Host computes a `WorkspaceDelta` from the source workspace.
//! 2. Host sends `ApplyDeltaRequest` (workspace path + delta) to the
//!    environment's REST access point.
//! 3. This handler opens the target repository at the specified path,
//!    applies the delta via [`ah_workspace_delta::apply_delta`], and
//!    returns an [`ApplyDeltaResponse`] summarising the outcome.
//!
//! # Error Handling
//!
//! - If the workspace path does not exist or is not a valid VCS repository,
//!   the endpoint returns HTTP 400 (Bad Request).
//! - If the delta application encounters a patch conflict, the response
//!   includes `success: false` with the conflicting layer name and details.
//! - Other internal errors (I/O, VCS failures) return HTTP 500.

use crate::ServerResult;
use crate::error::ServerError;
use crate::handlers::tasks::validate_workspace_path;
use crate::state::AppState;
use ah_repo::VcsRepo;
use ah_workspace_delta::compute::WorkspaceDelta;
use ah_workspace_delta::{DeltaApplyError, apply_delta};
use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};
use utoipa::ToSchema;

/// Request body for the delta application endpoint.
///
/// Contains the workspace path to apply the delta to and the delta itself.
/// The workspace must already be checked out at the delta's ancestor commit
/// for the application to succeed.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ApplyDeltaRequest {
    /// Absolute path to the workspace directory inside this environment.
    ///
    /// The directory must be a valid VCS repository checked out at the
    /// delta's ancestor commit.
    pub workspace_path: String,

    /// The workspace delta to apply.
    ///
    /// Contains layered patches (committed, staged, unstaged) plus
    /// untracked and binary file content.
    #[schema(value_type = Object)]
    pub delta: WorkspaceDelta,
}

/// Response body from the delta application endpoint.
///
/// Reports whether the delta was applied successfully, how many layers
/// and files were processed, and any error details on failure.
#[derive(Debug, Serialize, ToSchema)]
pub struct ApplyDeltaResponse {
    /// Whether the entire delta was applied successfully.
    ///
    /// `false` when any layer fails (e.g., a patch conflict). In that
    /// case, `error` and `conflict_layer` provide details.
    pub success: bool,

    /// Number of patch layers (committed, staged, unstaged) that were
    /// applied. Does not count untracked or binary file writes.
    pub layers_applied: usize,

    /// Number of untracked files written to the filesystem.
    pub untracked_files_written: usize,

    /// Number of binary files written to the filesystem.
    pub binary_files_written: usize,

    /// Human-readable error message when `success` is `false`.
    ///
    /// `None` when the application succeeded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,

    /// Name of the delta layer that caused a conflict, if any.
    ///
    /// One of `"committed"`, `"staged"`, or `"unstaged"`.
    /// `None` when no conflict occurred.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_layer: Option<String>,
}

/// Apply a workspace delta inside this environment.
///
/// `POST /api/v1/delta/apply`
///
/// Receives a [`WorkspaceDelta`] and applies it to the workspace at the
/// specified path. The workspace must already be checked out at the
/// delta's ancestor commit.
///
/// # Request Body
///
/// JSON-encoded [`ApplyDeltaRequest`] containing:
/// - `workspace_path`: absolute path to the target repository
/// - `delta`: the [`WorkspaceDelta`] to apply
///
/// # Response
///
/// JSON-encoded [`ApplyDeltaResponse`] with application results.
///
/// # Status Codes
///
/// - `200 OK` — delta applied successfully (or with a reported conflict)
/// - `400 Bad Request` — workspace path invalid or not a VCS repository
/// - `500 Internal Server Error` — unexpected I/O or VCS error
#[utoipa::path(
    post,
    path = "/api/v1/delta/apply",
    request_body = ApplyDeltaRequest,
    responses(
        (status = 200, description = "Delta application result", body = ApplyDeltaResponse),
        (status = 400, description = "Invalid workspace path"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn apply_delta_handler(
    State(state): State<AppState>,
    Json(request): Json<ApplyDeltaRequest>,
) -> ServerResult<Json<ApplyDeltaResponse>> {
    let workspace_path = std::path::Path::new(&request.workspace_path);

    info!(
        workspace_path = %workspace_path.display(),
        ancestor_commit = request.delta.ancestor_commit.as_str(),
        head_commit = request.delta.head_commit.as_str(),
        "received delta application request"
    );

    validate_workspace_path(&request.workspace_path, &state.config.execution).map_err(|err| {
        warn!(
            workspace_path = %workspace_path.display(),
            error = %err,
            "delta application rejected workspace path outside configured execution boundary"
        );
        ServerError::BadRequest(err)
    })?;

    // Validate that the workspace path exists and is a directory.
    if !workspace_path.is_dir() {
        warn!(
            workspace_path = %workspace_path.display(),
            "workspace path does not exist or is not a directory"
        );
        return Err(ServerError::BadRequest(format!(
            "workspace path '{}' does not exist or is not a directory",
            workspace_path.display()
        )));
    }

    // Open the VCS repository at the workspace path.
    let repo = VcsRepo::new(workspace_path).map_err(|e| {
        warn!(
            workspace_path = %workspace_path.display(),
            error = %e,
            "failed to open VCS repository at workspace path"
        );
        ServerError::BadRequest(format!(
            "failed to open VCS repository at '{}': {}",
            workspace_path.display(),
            e
        ))
    })?;

    debug!(
        repo_root = %repo.root().display(),
        "opened VCS repository for delta application"
    );

    // Apply the delta using the same code path as local delta application.
    //
    // We run this in a blocking task because `apply_delta` performs synchronous
    // filesystem and VCS operations that could block the async runtime.
    let delta = request.delta;
    let result = tokio::task::spawn_blocking(move || apply_delta(&repo, &delta))
        .await
        .map_err(|e| ServerError::Internal(format!("delta application task panicked: {}", e)))?;

    match result {
        Ok(app_result) => {
            let layers_applied = app_result.layers.len();

            info!(
                success = app_result.success,
                layers_applied = layers_applied,
                untracked = app_result.untracked_files_written,
                binary = app_result.binary_files_written,
                "delta application completed"
            );

            Ok(Json(ApplyDeltaResponse {
                success: app_result.success,
                layers_applied,
                untracked_files_written: app_result.untracked_files_written,
                binary_files_written: app_result.binary_files_written,
                error: None,
                conflict_layer: None,
            }))
        }
        Err(apply_err) => {
            if let DeltaApplyError::InvalidPath { path, reason } = &apply_err {
                warn!(
                    path = path.as_str(),
                    reason = reason.as_str(),
                    "delta application rejected an invalid file path"
                );
                return Err(ServerError::BadRequest(format!(
                    "invalid delta path '{}': {}",
                    path, reason
                )));
            }

            // Extract conflict information when available.
            let (error_msg, conflict_layer) = match &apply_err {
                DeltaApplyError::PatchConflict { layer, details } => {
                    warn!(
                        layer = %layer,
                        details = details.as_str(),
                        "delta application failed due to patch conflict"
                    );
                    (
                        format!("patch conflict in {} layer: {}", layer, details),
                        Some(format!("{}", layer)),
                    )
                }
                DeltaApplyError::Vcs(vcs_err) => {
                    warn!(
                        error = %vcs_err,
                        "delta application failed due to VCS error"
                    );
                    (format!("VCS error: {}", vcs_err), None)
                }
                DeltaApplyError::Io(io_err) => {
                    warn!(
                        error = %io_err,
                        "delta application failed due to IO error"
                    );
                    (format!("IO error: {}", io_err), None)
                }
                DeltaApplyError::InvalidPath { .. } => unreachable!("handled above"),
            };

            // Return a 200 response with success=false rather than an HTTP
            // error status, because the request was valid and we have structured
            // error information to return. The caller can inspect `success`,
            // `error`, and `conflict_layer` fields to determine next steps.
            Ok(Json(ApplyDeltaResponse {
                success: false,
                layers_applied: 0,
                untracked_files_written: 0,
                binary_files_written: 0,
                error: Some(error_msg),
                conflict_layer,
            }))
        }
    }
}
