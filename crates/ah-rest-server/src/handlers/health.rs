// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Health check endpoints

use crate::config::DeploymentMode;
use crate::config::ServerConfig;
use crate::{ServerResult, error::ServerError, state::AppState};
use ah_local_db::SessionStore as DbSessionStore;
use ah_rest_api_contract::ProblemDetails;
use axum::{Json, extract::State};
use serde::Serialize;
use std::path::{Path, PathBuf};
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

/// Detail response of `GET /api/v1/server/status`
/// (`specs/One-Click-Cloud-Launchers.md` § Health Check & Operational
/// Verification). Deployment facts live here, behind authentication, and never
/// on the public [`HealthResponse`] probe.
#[derive(Serialize, ToSchema)]
pub struct ServerStatusResponse {
    /// Always `"ok"`: the server answered.
    pub status: String,
    /// The build's edition. This server is the open-source edition: `"oss"`.
    pub edition: String,
    /// `"single-user"` or `"multi-tenant"` ([`DeploymentMode`]).
    pub deployment_mode: String,
    /// Whether the hub's owner claim happened: `bootstrap/redeemed.marker` or
    /// the owner key's verifier exists under the hub state directory. `false`
    /// for a deployment without bootstrap state.
    pub bootstrap_redeemed: bool,
    /// Whether the hub state directory (`AH_HUB_STATE_DIR`, else
    /// `/var/lib/ah`) is a mount point of its own, i.e. the persistent data
    /// volume is attached. `false` when the mount table cannot be read.
    pub storage_mounted: bool,
}

/// Mount table of the manager's view (`proc_pid_mountinfo(5)`): a service's own
/// namespace bind-mounts its writable paths, which would make any directory
/// look like a mount point, so PID 1's table is the truthful one.
const PID1_MOUNTINFO: &str = "/proc/1/mountinfo";
/// This process's own table, used when PID 1's is unreadable (not root).
const SELF_MOUNTINFO: &str = "/proc/self/mountinfo";

/// Whether `path` is listed as a mount point in `mountinfo` text. The mount
/// point is the fifth field; whitespace and backslash in it are octal escapes
/// (`\040`). See <https://man7.org/linux/man-pages/man5/proc_pid_mountinfo.5.html>.
pub fn is_mount_point(path: &Path, mountinfo: &str) -> bool {
    mountinfo.lines().any(|line| {
        line.split_whitespace()
            .nth(4)
            .is_some_and(|field| Path::new(&unescape_mountinfo(field)) == path)
    })
}

fn unescape_mountinfo(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let octal = (bytes[index] == b'\\' && index + 3 < bytes.len())
            .then(|| std::str::from_utf8(&bytes[index + 1..index + 4]).ok())
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        match octal {
            Some(byte) => {
                out.push(byte);
                index += 4;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The hub state directory: the bootstrap state's, else `AH_HUB_STATE_DIR`,
/// else the appliance default.
fn hub_state_dir(config: &ServerConfig) -> PathBuf {
    if let Some(state) = &config.bootstrap_state {
        return state.state_dir().to_path_buf();
    }
    std::env::var_os(crate::bootstrap_token::STATE_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(crate::bootstrap_token::DEFAULT_STATE_DIR))
}

/// Whether `state_dir` is a mount point of its own. Any failure (missing
/// directory, unreadable table) is "not verified as mounted", never an error:
/// the endpoint reports a fact and must stay answerable on a broken host.
fn storage_mounted(state_dir: &Path, mountinfo_override: Option<&Path>) -> bool {
    let Ok(resolved) = state_dir.canonicalize() else {
        return false;
    };
    let table = match mountinfo_override {
        Some(path) => std::fs::read_to_string(path),
        None => std::fs::read_to_string(PID1_MOUNTINFO)
            .or_else(|_| std::fs::read_to_string(SELF_MOUNTINFO)),
    };
    table.is_ok_and(|table| is_mount_point(&resolved, &table))
}

fn deployment_mode_label(mode: DeploymentMode) -> &'static str {
    match mode {
        DeploymentMode::SingleUser => "single-user",
        DeploymentMode::MultiTenant => "multi-tenant",
    }
}

/// Authenticated server status (deployment facts). Authentication is the
/// ordinary `/api/v1` middleware: only the probes and the OpenAPI document are
/// exempt, so this route is protected without a new exemption.
#[utoipa::path(
    get,
    path = "/api/v1/server/status",
    responses(
        (status = 200, description = "Deployment facts of this server", body = ServerStatusResponse),
        (status = 401, description = "Missing or invalid credentials", body = ProblemDetails)
    )
)]
pub async fn server_status(
    State(state): State<AppState>,
) -> ServerResult<Json<ServerStatusResponse>> {
    let config = &state.config;
    let state_dir = hub_state_dir(config);
    let bootstrap_redeemed = config.bootstrap_state.as_ref().is_some_and(|bootstrap| {
        bootstrap.status() == crate::bootstrap_token::ClaimStatus::Redeemed
    });
    // File system reads, off the async worker.
    let mountinfo = config.hub_mountinfo_path.clone();
    let storage_mounted =
        tokio::task::spawn_blocking(move || storage_mounted(&state_dir, mountinfo.as_deref()))
            .await
            .unwrap_or(false);
    Ok(Json(ServerStatusResponse {
        status: "ok".to_string(),
        edition: "oss".to_string(),
        deployment_mode: deployment_mode_label(config.deployment_mode).to_string(),
        bootstrap_redeemed,
        storage_mounted,
    }))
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

/// Whether this is a release build: a `release`-channel build
/// ([Versioning-Strategy.md § Build Identification](../../../../specs/Versioning-Strategy.md#build-identification)),
/// tagged or not. Git metadata does not decide it.
fn is_release_build() -> bool {
    ah_domain_types::BUILD_CHANNEL == ah_domain_types::BuildChannel::Release
}

/// The version string for display ([`ah_domain_types::display_version`]),
/// the same one `ah --version` reports.
fn version_string() -> String {
    ah_domain_types::display_version(
        ah_domain_types::BUILD_CHANNEL,
        PKG_VERSION,
        GIT_SHA,
        GIT_BRANCH,
        git_dirty(),
    )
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

/// `GET /metrics` on a server that names its component
/// (`ServerConfig::build_info_component`): the `ah_build_info{component,
/// version}` series in the Prometheus text format.
pub fn build_info_metrics(component: &'static str) -> impl axum::response::IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        ah_domain_types::build_info_exposition(component),
    )
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn the_version_endpoint_follows_this_binarys_channel() {
        // A release-channel build reports the plain version and is_release; a
        // dev build `-dev` with its metadata. Run in both channels.
        let response = super::version().await.expect("version endpoint").0;
        let pkg = env!("CARGO_PKG_VERSION");
        match ah_domain_types::BUILD_CHANNEL {
            ah_domain_types::BuildChannel::Release => {
                assert!(response.build_info.is_release);
                assert_eq!(response.version, pkg);
            }
            ah_domain_types::BuildChannel::Dev => {
                assert!(!response.build_info.is_release);
                assert!(
                    response.version.starts_with(&format!("{pkg}-dev")),
                    "{}",
                    response.version
                );
            }
        }
    }

    use super::*;

    #[test]
    fn mount_point_is_the_fifth_field_and_whole_path() {
        let table = "41 22 8:2 / /var/lib/ah rw - ext4 /dev/sdb1 rw\n";
        assert!(is_mount_point(Path::new("/var/lib/ah"), table));
        assert!(!is_mount_point(Path::new("/var/lib"), table));
        assert!(!is_mount_point(Path::new("/var/lib/ah/sub"), table));
    }

    #[test]
    fn mount_point_octal_escapes_are_decoded() {
        let table = "41 22 8:2 / /mnt/with\\040space rw - ext4 /dev/sdb1 rw\n";
        assert!(is_mount_point(Path::new("/mnt/with space"), table));
    }

    #[test]
    fn deployment_modes_have_stable_labels() {
        assert_eq!(
            deployment_mode_label(DeploymentMode::SingleUser),
            "single-user"
        );
        assert_eq!(
            deployment_mode_label(DeploymentMode::MultiTenant),
            "multi-tenant"
        );
    }
}
