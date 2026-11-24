// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client-side remote delta application.
//!
//! Provides functionality to send a computed [`WorkspaceDelta`] to a remote
//! environment's REST access point for application. This is the client-side
//! counterpart of the server's `POST /api/v1/delta/apply` endpoint.
//!
//! # Usage
//!
//! ```ignore
//! use ah_workspace_delta::remote::apply_delta_remote;
//! use ah_workspace_delta::compute::WorkspaceDelta;
//!
//! let result = apply_delta_remote(
//!     "http://container-host:8080",
//!     "/workspace/my-project",
//!     &delta,
//! ).await?;
//!
//! if result.success {
//!     println!("Delta applied: {} layers", result.layers_applied);
//! } else {
//!     tracing::warn!("Failed: {}", result.error.unwrap_or_default());
//! }
//! ```

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::compute::WorkspaceDelta;

/// Request body sent to the remote delta application endpoint.
///
/// Matches the `ApplyDeltaRequest` type on the server side.
#[derive(Debug, Serialize)]
pub struct ApplyDeltaRequest {
    /// Absolute path to the workspace directory inside the remote environment.
    pub workspace_path: String,

    /// The workspace delta to apply.
    pub delta: WorkspaceDelta,
}

/// Response from the remote delta application endpoint.
///
/// Mirrors the `ApplyDeltaResponse` type on the server side. Contains
/// structured information about the outcome of the delta application.
#[derive(Debug, Deserialize)]
pub struct ApplyDeltaResponse {
    /// Whether the entire delta was applied successfully.
    pub success: bool,

    /// Number of patch layers that were applied.
    pub layers_applied: usize,

    /// Number of untracked files written to the filesystem.
    pub untracked_files_written: usize,

    /// Number of binary files written to the filesystem.
    pub binary_files_written: usize,

    /// Human-readable error message when `success` is `false`.
    pub error: Option<String>,

    /// Name of the delta layer that caused a conflict, if any.
    pub conflict_layer: Option<String>,
}

/// Errors that can occur during remote delta application.
#[derive(Debug, thiserror::Error)]
pub enum RemoteDeltaError {
    /// The HTTP request to the remote endpoint failed.
    ///
    /// This covers network errors, DNS resolution failures, connection
    /// timeouts, and other transport-level problems.
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    /// The remote endpoint returned a non-success HTTP status code.
    ///
    /// The `status` field contains the HTTP status code and `body` contains
    /// whatever error response the server returned.
    #[error("remote endpoint returned HTTP {status}: {body}")]
    ServerError {
        /// The HTTP status code returned by the server.
        status: u16,
        /// The response body (may be a Problem+JSON document or plain text).
        body: String,
    },
}

/// Send a delta to a remote environment's REST access point for application.
///
/// This is the client-side counterpart of the server's `POST /api/v1/delta/apply`.
/// It serialises the delta as JSON, sends it to the remote endpoint, and
/// deserialises the structured response.
///
/// # Arguments
///
/// * `rest_url` - Base URL of the remote environment's REST server
///   (e.g., `"http://container-host:8080"`). The `/api/v1/delta/apply`
///   path is appended automatically.
/// * `workspace_path` - Absolute path to the workspace directory inside
///   the remote environment.
/// * `delta` - The workspace delta to apply.
///
/// # Returns
///
/// An `ApplyDeltaResponse` on success, or a `RemoteDeltaError` if the
/// HTTP request fails or the server returns an error status.
///
/// Note that a successful HTTP response may still have `success: false`
/// in the response body (e.g., due to a patch conflict). Callers should
/// check `response.success` to determine whether the delta was actually
/// applied.
///
/// # Example
///
/// ```ignore
/// let response = apply_delta_remote(
///     "http://10.0.2.15:8080",
///     "/home/user/project",
///     &delta,
/// ).await?;
///
/// if !response.success {
///     if let Some(layer) = &response.conflict_layer {
///         println!("Conflict in layer: {}", layer);
///     }
/// }
/// ```
pub async fn apply_delta_remote(
    rest_url: &str,
    workspace_path: &str,
    delta: &WorkspaceDelta,
) -> Result<ApplyDeltaResponse, RemoteDeltaError> {
    let endpoint = format!("{}/api/v1/delta/apply", rest_url.trim_end_matches('/'));

    info!(
        endpoint = endpoint.as_str(),
        workspace_path = workspace_path,
        ancestor_commit = delta.ancestor_commit.as_str(),
        "sending delta to remote environment"
    );

    let request_body = ApplyDeltaRequest {
        workspace_path: workspace_path.to_string(),
        delta: delta.clone(),
    };

    // Trusts the CA the environment's catalog entry names (`ca_cert_file`).
    let client = ah_rest_client::trust::client_builder(&endpoint).build()?;
    let response = client.post(&endpoint).json(&request_body).send().await?;

    let status = response.status();
    debug!(
        status = status.as_u16(),
        "received response from remote delta endpoint"
    );

    if !status.is_success() {
        let body = response.text().await.unwrap_or_else(|e| {
            warn!(error = %e, "failed to read error response body");
            "<unable to read response body>".to_string()
        });
        return Err(RemoteDeltaError::ServerError {
            status: status.as_u16(),
            body,
        });
    }

    let result: ApplyDeltaResponse = response.json().await?;

    info!(
        success = result.success,
        layers_applied = result.layers_applied,
        untracked = result.untracked_files_written,
        binary = result.binary_files_written,
        "remote delta application complete"
    );

    Ok(result)
}
