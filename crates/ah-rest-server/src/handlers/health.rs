// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Health check endpoints

use crate::{ServerResult, error::ServerError, state::AppState};
use ah_local_db::SessionStore as DbSessionStore;
use ah_rest_api_contract::ProblemDetails;
use axum::{Json, extract::State};
use serde::Serialize;
use utoipa::ToSchema;

/// Health check response
#[derive(Serialize, ToSchema)]
pub struct HealthResponse {
    pub status: String,
    pub timestamp: String,
}

/// Version response
#[derive(Serialize, ToSchema)]
pub struct VersionResponse {
    /// Version string (e.g., "0.1.0" or "0.1.0-dev+a1b2c3d.main")
    pub version: String,
    /// Detailed build information
    pub build_info: BuildInfo,
}

/// Build information embedded at compile time
#[derive(Serialize, ToSchema)]
pub struct BuildInfo {
    /// Package version from Cargo.toml
    pub pkg_version: String,
    /// Short git commit SHA
    pub git_sha: Option<String>,
    /// Git branch name
    pub git_branch: Option<String>,
    /// Whether the working tree has uncommitted changes
    pub git_dirty: bool,
    /// Git describe output (includes tag info)
    pub git_describe: Option<String>,
    /// Build profile (debug/release)
    pub build_profile: String,
    /// Build timestamp (YYYY-MM-DD)
    pub build_timestamp: String,
    /// Whether this is a release build
    pub is_release: bool,
}

/// Health check endpoint
#[utoipa::path(
    get,
    path = "/api/v1/healthz",
    responses(
        (status = 200, description = "Server is healthy", body = HealthResponse)
    )
)]
pub async fn health_check() -> ServerResult<Json<HealthResponse>> {
    let response = HealthResponse {
        status: "ok".to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
    };
    Ok(Json(response))
}

/// Readiness check endpoint.
///
/// Unlike the liveness endpoint, readiness is stateful: it verifies that the
/// database schema needed by the production session-list path is available.
#[utoipa::path(
    get,
    path = "/api/v1/readyz",
    responses(
        (status = 200, description = "Server is ready to accept requests", body = HealthResponse),
        (status = 503, description = "Required database schema is not ready", body = ProblemDetails)
    )
)]
pub async fn readiness_check(State(state): State<AppState>) -> ServerResult<Json<HealthResponse>> {
    DbSessionStore::validate_list_schema(state.db.pool()).await.map_err(|error| {
        ServerError::ServiceUnavailable(format!("Database session schema is not ready: {error}"))
    })?;
    let response = HealthResponse {
        status: "ready".to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
    };
    Ok(Json(response))
}

/// Cargo package version from Cargo.toml
const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Git commit SHA (short hash), or empty if not in a git repo
const GIT_SHA: &str = match option_env!("GIT_SHA") {
    Some(s) => s,
    None => "",
};

/// Git branch name, or empty if not in a git repo
const GIT_BRANCH: &str = match option_env!("GIT_BRANCH") {
    Some(s) => s,
    None => "",
};

/// Whether the working tree has uncommitted changes ("true" or "false")
const GIT_DIRTY_STR: &str = match option_env!("GIT_DIRTY") {
    Some(s) => s,
    None => "false",
};

/// Git describe output (includes tag info), or empty
const GIT_DESCRIBE: &str = match option_env!("GIT_DESCRIBE") {
    Some(s) => s,
    None => "",
};

/// Build profile ("debug" or "release")
const BUILD_PROFILE: &str = match option_env!("BUILD_PROFILE") {
    Some(s) => s,
    None => "unknown",
};

/// Build timestamp (YYYY-MM-DD)
const BUILD_TIMESTAMP: &str = match option_env!("BUILD_TIMESTAMP") {
    Some(s) => s,
    None => "unknown",
};

/// Whether the working tree has uncommitted changes
fn git_dirty() -> bool {
    GIT_DIRTY_STR == "true"
}

/// Check if this is a release build (built from a version tag).
fn is_release_build() -> bool {
    if git_dirty() {
        return false;
    }

    if GIT_DESCRIBE.is_empty() {
        return false;
    }

    // Release if describe is just `vX.Y.Z` without additional commits
    // Non-release would be like `v0.1.0-5-ga1b2c3d` (5 commits after tag)
    !GIT_DESCRIBE.contains("-g")
}

/// Generate the version string for display.
///
/// Format:
/// - Release: `0.1.0`
/// - Dev: `0.1.0-dev+a1b2c3d.main`
/// - Dirty: `0.1.0-dev+a1b2c3d.dirty`
fn version_string() -> String {
    if is_release_build() {
        return PKG_VERSION.to_string();
    }

    let mut version = format!("{}-dev", PKG_VERSION);

    if !GIT_SHA.is_empty() {
        version.push('+');
        version.push_str(GIT_SHA);

        if git_dirty() {
            version.push_str(".dirty");
        } else if !GIT_BRANCH.is_empty() {
            version.push('.');
            // Sanitize branch name (replace / with -)
            version.push_str(&GIT_BRANCH.replace('/', "-"));
        }
    }

    version
}

/// Version endpoint
#[utoipa::path(
    get,
    path = "/api/v1/version",
    responses(
        (status = 200, description = "Server version information", body = VersionResponse)
    )
)]
pub async fn version() -> ServerResult<Json<VersionResponse>> {
    let response = VersionResponse {
        version: version_string(),
        build_info: BuildInfo {
            pkg_version: PKG_VERSION.to_string(),
            git_sha: if GIT_SHA.is_empty() {
                None
            } else {
                Some(GIT_SHA.to_string())
            },
            git_branch: if GIT_BRANCH.is_empty() {
                None
            } else {
                Some(GIT_BRANCH.to_string())
            },
            git_dirty: git_dirty(),
            git_describe: if GIT_DESCRIBE.is_empty() {
                None
            } else {
                Some(GIT_DESCRIBE.to_string())
            },
            build_profile: BUILD_PROFILE.to_string(),
            build_timestamp: BUILD_TIMESTAMP.to_string(),
            is_release: is_release_build(),
        },
    };
    Ok(Json(response))
}
