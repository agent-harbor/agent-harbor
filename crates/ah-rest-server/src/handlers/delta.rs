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
//! # Who may apply, and where
//!
//! The route writes a host path the caller names, so only a single-user server
//! serves it (`specs/REST-Service/API.md` § Workspace Delta Application):
//!
//! - the router mounts it only on a single-user, non-hosted server, and the
//!   handler refuses a multi-tenant server `403` again;
//! - the data-auth layer admits only the owner's verified REST credential
//!   (`crate::data_auth::is_delta_apply_route`) and marks the request with
//!   [`DataPrincipal::RestCredential`], which the handler requires;
//! - the target is confined to the owner's workspace roots (the server's
//!   `workspace_root` and `execution.allowed_workspace_prefixes`), compared
//!   after canonicalization so neither `..` nor a symbolic link escapes them,
//!   and the opened repository's root and its git directory (a linked
//!   worktree's or submodule's included) must lie inside them too. No root
//!   configured means every request is refused. `ah_workspace_delta` refuses
//!   delta paths inside `.git`.
//!
//! # Error Handling
//!
//! - A path outside the workspace roots, or a server with none, is HTTP 403.
//! - If the workspace path does not exist or is not a valid VCS repository,
//!   the endpoint returns HTTP 400 (Bad Request).
//! - If the delta application encounters a patch conflict, the response
//!   includes `success: false` with the conflicting layer name and details.
//! - Other internal errors (I/O, VCS failures) return HTTP 500.

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::state::AppState;
use ah_repo::VcsRepo;
use ah_workspace_delta::compute::WorkspaceDelta;
use ah_workspace_delta::{DeltaApplyError, apply_delta};
use axum::{Extension, Json, extract::State};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};
use utoipa::ToSchema;

/// The route as the API router mounts it (under `/api/v1`).
pub const DELTA_APPLY_ROUTE: &str = "/delta/apply";
/// The full request path the data-auth layer matches.
pub const DELTA_APPLY_PATH: &str = "/api/v1/delta/apply";

/// The owner's workspace roots, canonicalized: the server's `workspace_root`
/// and each `execution.allowed_workspace_prefixes` entry. A configured root
/// that does not exist confines nothing and is left out.
fn canonical_workspace_roots(state: &AppState) -> Vec<PathBuf> {
    let config = &state.config;
    config
        .workspace_root
        .iter()
        .chain(config.execution.allowed_workspace_prefixes.iter().flatten())
        .filter_map(|root| match std::fs::canonicalize(root) {
            Ok(root) => Some(root),
            Err(error) => {
                warn!(
                    root = %root.display(),
                    error = %error,
                    "delta application ignores a workspace root it cannot canonicalize"
                );
                None
            }
        })
        .collect()
}

/// Whether the canonical `path` lies inside one of the canonical `roots`, by
/// path component (so `/w/a` does not admit `/w/a-evil`).
fn within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path.starts_with(root))
}

/// Whether the repository's metadata directories lie inside `roots`. Applying
/// a delta runs git in the checkout, which writes the index and objects into
/// its git directory, so a checkout inside the roots whose git directory is
/// elsewhere would still write outside them: a linked worktree or submodule
/// (`.git` is a file naming `gitdir:`, and a linked worktree's `commondir`), or
/// a `.git` that is a symbolic link. Each is canonicalized and must be inside.
/// A metadata path that exists but cannot be resolved is refused.
fn metadata_within_roots(repo_root: &Path, roots: &[PathBuf]) -> bool {
    let inside = |path: &Path| {
        std::fs::canonicalize(path)
            .map(|path| within_roots(&path, roots))
            .unwrap_or(false)
    };
    for name in [".git", ".hg"] {
        let meta = repo_root.join(name);
        if std::fs::symlink_metadata(&meta).is_err() {
            continue;
        }
        if !inside(&meta) {
            return false;
        }
        if name != ".git" || !meta.is_file() {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&meta) else {
            return false;
        };
        let Some(gitdir) =
            contents.lines().find_map(|line| line.strip_prefix("gitdir:")).map(str::trim)
        else {
            return false;
        };
        let gitdir = repo_root.join(gitdir);
        if !inside(&gitdir) {
            return false;
        }
        if let Ok(commondir) = std::fs::read_to_string(gitdir.join("commondir")) {
            if !inside(&gitdir.join(commondir.trim())) {
                return false;
            }
        }
    }
    true
}

/// Resolve `requested` to the canonical directory the delta may be written to,
/// or refuse it: `403` when no root is configured or the canonical path (every
/// `..` and symbolic link resolved) is outside the roots, `400` when it is not
/// an absolute path to an existing directory.
fn confine_workspace_path(requested: &str, roots: &[PathBuf]) -> ServerResult<PathBuf> {
    if roots.is_empty() {
        return Err(ServerError::Forbidden(
            "delta application is refused: this server has no workspace root configured \
             (workspace_root or execution.allowed_workspace_prefixes)"
                .to_string(),
        ));
    }
    let path = Path::new(requested);
    if !path.is_absolute() {
        return Err(ServerError::BadRequest(format!(
            "workspace path '{requested}' must be an absolute path"
        )));
    }
    let canonical = std::fs::canonicalize(path).map_err(|error| {
        ServerError::BadRequest(format!(
            "workspace path '{requested}' does not exist or cannot be resolved: {error}"
        ))
    })?;
    if !within_roots(&canonical, roots) {
        return Err(ServerError::Forbidden(format!(
            "workspace path '{requested}' is outside this server's workspace roots"
        )));
    }
    if !canonical.is_dir() {
        return Err(ServerError::BadRequest(format!(
            "workspace path '{requested}' is not a directory"
        )));
    }
    Ok(canonical)
}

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
/// - `401 Unauthorized` — no verified owner REST credential
/// - `403 Forbidden` — multi-tenant server, a non-owner credential, or a path
///   outside the workspace roots
/// - `500 Internal Server Error` — unexpected I/O or VCS error
#[utoipa::path(
    post,
    path = "/api/v1/delta/apply",
    request_body = ApplyDeltaRequest,
    responses(
        (status = 200, description = "Delta application result", body = ApplyDeltaResponse),
        (status = 400, description = "Invalid workspace path"),
        (status = 401, description = "No verified owner REST credential"),
        (status = 403, description = "Not served here, or path outside the workspace roots"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn apply_delta_handler(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    Json(request): Json<ApplyDeltaRequest>,
) -> ServerResult<Json<ApplyDeltaResponse>> {
    // Defence in depth: the router does not mount the route on a multi-tenant
    // server, and the data-auth layer refuses it there.
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        warn!("delta application refused on a multi-tenant deployment");
        return Err(ServerError::Forbidden(
            "delta application writes host checkouts and is not served by a multi-tenant \
             deployment"
                .to_string(),
        ));
    }
    // The data-auth layer marks a request that carried the owner's verified
    // REST credential; a router that mounts the handler without it admits none.
    if !matches!(principal.as_deref(), Some(DataPrincipal::RestCredential)) {
        warn!("delta application refused: no owner REST credential was authenticated");
        return Err(ServerError::DataAuthRequired(
            "delta application needs the owner's REST credential (ApiKey or Bearer)".to_string(),
        ));
    }

    info!(
        workspace_path = request.workspace_path.as_str(),
        ancestor_commit = request.delta.ancestor_commit.as_str(),
        head_commit = request.delta.head_commit.as_str(),
        "received delta application request"
    );

    let roots = canonical_workspace_roots(&state);
    let workspace_path =
        confine_workspace_path(&request.workspace_path, &roots).map_err(|err| {
            warn!(
                workspace_path = request.workspace_path.as_str(),
                error = %err,
                "delta application rejected the workspace path"
            );
            err
        })?;

    // Open the VCS repository at the canonical workspace path.
    let repo = VcsRepo::new(&workspace_path).map_err(|e| {
        warn!(
            workspace_path = %workspace_path.display(),
            error = %e,
            "failed to open VCS repository at workspace path"
        );
        ServerError::BadRequest(format!(
            "failed to open VCS repository at '{}': {}",
            request.workspace_path, e
        ))
    })?;

    // The repository is discovered upwards from the path, so its root may
    // enclose a root; the delta writes relative to that root, and git writes
    // into its git directory, so both must be confined too.
    let repo_root_inside = std::fs::canonicalize(repo.root())
        .map(|root| within_roots(&root, &roots) && metadata_within_roots(&root, &roots))
        .unwrap_or(false);
    if !repo_root_inside {
        warn!(
            repo_root = %repo.root().display(),
            "delta application rejected a repository whose root is outside the workspace roots"
        );
        return Err(ServerError::Forbidden(format!(
            "the repository at workspace path '{}', or its git directory, is outside this \
             server's workspace roots",
            request.workspace_path
        )));
    }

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
