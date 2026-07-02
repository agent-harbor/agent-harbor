// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starting point management REST API endpoints.
//!
//! These handlers expose the [`StartingPointProvider`] trait operations via
//! REST endpoints under `/api/v1/starting-points`. They support creating,
//! listing, fetching, and deleting session starting points (clean-clone,
//! clean-build, dirty snapshots).
//!
//! The starting point provider is accessed from [`AppState::starting_point_provider`].
//! When no provider is configured (field is `None`), all endpoints return
//! 501 Not Implemented.
//!
//! # Endpoints
//!
//! | Method | Path                          | Handler                     |
//! |--------|-------------------------------|-----------------------------|
//! | POST   | `/api/v1/starting-points`     | [`create_starting_point`]   |
//! | GET    | `/api/v1/starting-points`     | [`list_starting_points`]    |
//! | GET    | `/api/v1/starting-points/:id` | [`get_starting_point`]      |
//! | DELETE | `/api/v1/starting-points/:id` | [`delete_starting_point`]   |
//!
//! See the *Session Starting Points* specification for the full design:
//! `specs/Public/Session-Starting-Points.md`

use crate::state::AppState;
use crate::{
    config::DeploymentMode,
    error::{ServerError, ServerResult},
};
use ah_config_types::starting_point::TrackedRefConfig;
use ah_domain_types::starting_point::{
    BuildConfig, StartingPointArtifact, StartingPointId, StartingPointKind,
};
use ah_local_db::TenantContext;
use ah_starting_point::StartingPointProvider;
use ah_starting_point::branch_maintenance::{
    BranchMaintenanceRefresh, BranchMaintenanceService, BranchMaintenanceStatus, RefreshTrigger,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{debug, info};

// ---------------------------------------------------------------------------
// Request / Response types
// ---------------------------------------------------------------------------

/// Request body for `POST /api/v1/starting-points`.
///
/// Creates a new session starting point by cloning a repository at a given
/// commit and optionally running a build command.
#[derive(Debug, Deserialize)]
pub struct CreateStartingPointRequest {
    /// Repository URL (local path or remote Git URL).
    pub repo_url: String,

    /// Commit hash to check out. If omitted, the provider uses the
    /// repository's current HEAD.
    pub commit: Option<String>,

    /// Shell command to execute after checkout (only for `clean-build` kind).
    /// Ignored for `clean-clone` and `dirty` kinds.
    pub build_command: Option<String>,

    /// The kind of starting point to create.
    /// Accepted values: `"clean-clone"`, `"clean-build"`, `"dirty"`.
    pub kind: String,
}

/// JSON representation of a single starting point returned by the API.
///
/// This is a projection of the internal [`StartingPoint`] domain type,
/// exposing only the fields that are useful to API consumers and formatting
/// timestamps as ISO 8601 strings.
#[derive(Debug, Serialize)]
pub struct StartingPointResponse {
    /// Unique identifier for this starting point.
    pub id: String,

    /// Kind of starting point (`"clean-clone"`, `"clean-build"`, `"dirty"`).
    pub kind: String,

    /// Repository URL this starting point is associated with.
    pub repo_url: String,

    /// Base commit hash this starting point was created from.
    pub base_commit: String,

    /// ISO 8601 timestamp of when the starting point was created.
    pub created_at: String,

    /// Disk space consumed by this starting point (delta from parent), in bytes.
    pub disk_usage_bytes: u64,

    /// Wall-clock time taken to create this starting point, in milliseconds.
    pub creation_duration_ms: u64,

    /// Provider-neutral backing artifact metadata.
    pub artifact: Option<StartingPointArtifact>,

    /// Compatibility image artifact size in bytes, when this starting point is
    /// backed by a first-class artifact record.
    pub artifact_size_bytes: Option<u64>,

    /// Actual provider storage bytes for image-backed artifacts, when known.
    pub artifact_actual_size_bytes: Option<u64>,

    /// Logical, virtual, or guest-visible image bytes, when known.
    pub artifact_logical_size_bytes: Option<u64>,

    /// Estimated monthly cloud image storage cost in micros, when known.
    pub artifact_cloud_storage_cost_micros: Option<u64>,
}

/// Response for `GET /api/v1/starting-points` — lists matching starting points.
#[derive(Debug, Serialize)]
pub struct ListStartingPointsResponse {
    /// The matching starting points, ordered newest-first.
    pub starting_points: Vec<StartingPointResponse>,

    /// Number of starting points in the response.
    pub count: usize,
}

/// Response for `GET /api/v1/starting-points/branch-maintenance/status`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchMaintenanceStatusResponse {
    pub configured_tracked_refs: Vec<TrackedRefConfig>,
    pub statuses: Vec<BranchMaintenanceStatus>,
    pub count: usize,
}

/// Request body for branch-maintenance refresh triggers.
#[derive(Debug, Default, Deserialize)]
pub struct BranchMaintenanceRefreshRequest {
    #[serde(default, rename = "trackedRefs", alias = "tracked_refs")]
    pub tracked_refs: Option<Vec<TrackedRefConfig>>,
    pub trigger: Option<RefreshTrigger>,
}

/// Response for branch-maintenance refresh triggers.
#[derive(Debug, Serialize)]
pub struct BranchMaintenanceRefreshResponse {
    pub refreshes: Vec<BranchMaintenanceRefresh>,
    pub count: usize,
}

// ---------------------------------------------------------------------------
// Conversions
// ---------------------------------------------------------------------------

/// Convert a domain [`StartingPoint`] into its API response representation.
fn to_response(sp: &ah_domain_types::starting_point::StartingPoint) -> StartingPointResponse {
    // Serialize the kind using serde_json to get the kebab-case string
    // defined by the `#[serde(rename_all = "kebab-case")]` attribute on
    // `StartingPointKind`.
    let kind_str = serde_json::to_value(sp.kind)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| format!("{:?}", sp.kind));

    let artifact = sp.artifact_or_derived();
    let artifact_size_bytes = artifact.as_ref().map(|artifact| artifact.size_bytes);
    let artifact_actual_size_bytes =
        artifact.as_ref().and_then(|artifact| artifact.actual_size_bytes);
    let artifact_logical_size_bytes =
        artifact.as_ref().and_then(|artifact| artifact.logical_size_bytes);
    let artifact_cloud_storage_cost_micros = artifact.as_ref().and_then(|artifact| {
        artifact
            .cloud_storage_cost
            .as_ref()
            .and_then(|cost| cost.estimated_monthly_storage_cost_micros)
    });

    StartingPointResponse {
        id: sp.id.as_str().to_owned(),
        kind: kind_str,
        repo_url: sp.repo_url.clone(),
        base_commit: sp.base_commit.clone(),
        created_at: sp.created_at.to_rfc3339(),
        disk_usage_bytes: sp.disk_usage_bytes,
        creation_duration_ms: sp.creation_duration.as_millis() as u64,
        artifact,
        artifact_size_bytes,
        artifact_actual_size_bytes,
        artifact_logical_size_bytes,
        artifact_cloud_storage_cost_micros,
    }
}

/// Parse a user-supplied kind string into a [`StartingPointKind`].
///
/// Accepted values (case-insensitive):
/// - `"clean-clone"` or `"clean_clone"` → [`StartingPointKind::CleanClone`]
/// - `"clean-build"` or `"clean_build"` → [`StartingPointKind::CleanBuild`]
/// - `"dirty"` → [`StartingPointKind::Dirty`]
fn parse_kind(kind: &str) -> Result<StartingPointKind, ServerError> {
    match kind.to_lowercase().replace('_', "-").as_str() {
        "clean-clone" => Ok(StartingPointKind::CleanClone),
        "clean-build" => Ok(StartingPointKind::CleanBuild),
        "dirty" => Ok(StartingPointKind::Dirty),
        other => Err(ServerError::BadRequest(format!(
            "invalid starting point kind '{}'; expected one of: clean-clone, clean-build, dirty",
            other
        ))),
    }
}

// ---------------------------------------------------------------------------
// Helper: extract the provider from AppState
// ---------------------------------------------------------------------------

/// Extract the starting point provider from `AppState`, returning
/// 501 Not Implemented if no provider is configured.
fn get_provider(state: &AppState) -> ServerResult<&Arc<dyn StartingPointProvider>> {
    state.starting_point_provider.as_ref().ok_or_else(|| {
        ServerError::NotImplemented(
            "starting-points: no StartingPointProvider configured".to_string(),
        )
    })
}

fn get_branch_maintenance_service(
    state: &AppState,
) -> ServerResult<&Arc<BranchMaintenanceService>> {
    state.branch_maintenance_service.as_ref().ok_or_else(|| {
        ServerError::NotImplemented(
            "starting-points branch maintenance: no BranchMaintenanceService configured"
                .to_string(),
        )
    })
}

fn configured_branch_maintenance_refs(state: &AppState) -> ServerResult<Vec<TrackedRefConfig>> {
    let tracked_refs = state.branch_maintenance_tracked_refs.as_ref().clone();
    if tracked_refs.is_empty() {
        return Err(ServerError::BadRequest(
            "starting-points branch maintenance has no configured tracked refs".to_string(),
        ));
    }
    Ok(tracked_refs)
}

fn branch_maintenance_refs_for_request(
    state: &AppState,
    request: Option<&BranchMaintenanceRefreshRequest>,
) -> ServerResult<Vec<TrackedRefConfig>> {
    let configured = configured_branch_maintenance_refs(state)?;
    let Some(requested) = request.and_then(|request| request.tracked_refs.as_ref()) else {
        return Ok(configured);
    };
    if requested.is_empty() {
        return Ok(configured);
    }

    let mut filtered = Vec::with_capacity(requested.len());
    for requested_ref in requested {
        let Some(configured_ref) = configured.iter().find(|candidate| *candidate == requested_ref)
        else {
            return Err(ServerError::BadRequest(format!(
                "branch-maintenance refresh target {} {} ({}) is not configured on this server",
                requested_ref.project, requested_ref.ref_name, requested_ref.repo_url
            )));
        };
        if !filtered.contains(configured_ref) {
            filtered.push(configured_ref.clone());
        }
    }
    Ok(filtered)
}

fn allow_unregistered_starting_points(state: &AppState) -> bool {
    matches!(state.config.deployment_mode, DeploymentMode::SingleUser)
}

fn tenant_supplied_build_command_forbidden(
    state: &AppState,
    kind: StartingPointKind,
    build_command: Option<&str>,
) -> bool {
    matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
        && matches!(kind, StartingPointKind::CleanBuild)
        && build_command.is_some_and(|command| !command.trim().is_empty())
}

/// In multi-tenant mode, refuse any `repo_url` that does not name a recognised
/// remote VCS endpoint. The `HostFsStartingPointProvider` interprets `repo_url`
/// as a path argument to the configured Layer-1 snapshot provider (Git, Btrfs,
/// ZFS, AgentFS), which will happily clone/snapshot any host-readable directory
/// — including another tenant's source tree, the REST daemon's home, or
/// system configuration. Without scheme validation a tenant could mint a
/// starting point whose backing snapshot exposes that foreign content under
/// the attacker's tenant ownership. Single-user deployments still accept
/// arbitrary paths because the deployment owner is the only principal.
fn tenant_supplied_repo_url_forbidden(state: &AppState, repo_url: &str) -> bool {
    matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
        && !is_recognised_remote_repo_url(repo_url)
}

fn is_recognised_remote_repo_url(repo_url: &str) -> bool {
    let trimmed = repo_url.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Accept anything that carries an explicit URL scheme (`http://`,
    // `https://`, `git://`, `ssh://`, `memory://`, `s3://`, ...). The
    // `HostFsStartingPointProvider` would still need a real fetchable URL,
    // but other provider implementations (in-memory mock, custom plugins)
    // are free to interpret schemes their own way. The important property
    // is that an opaque scheme cannot be mistaken for a host filesystem
    // path, which is what the threat model cares about.
    if let Some(idx) = trimmed.find("://") {
        let scheme = &trimmed[..idx];
        let scheme_is_valid = !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if scheme_is_valid {
            // URI schemes are case-insensitive. `file:` URIs map straight to
            // host paths and are the exfil vector this guard exists to close.
            return !scheme.eq_ignore_ascii_case("file");
        }
    }
    if let Some(idx) = trimmed.find(':') {
        if trimmed[..idx].eq_ignore_ascii_case("file") {
            return false;
        }
    }
    // SCP-style `user@host:path`. Require an `@` before the first `:` and
    // reject anything that contains a path separator before that colon
    // (so `/etc:passwd` or `C:\\repo` is not mistaken for a remote URL).
    if let Some(colon) = trimmed.find(':') {
        let before_colon = &trimmed[..colon];
        let has_user_host = before_colon.contains('@')
            && !before_colon.contains('/')
            && !before_colon.contains('\\');
        if has_user_host {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Query parameters
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/starting-points`.
#[derive(Debug, Deserialize)]
pub struct ListStartingPointsQuery {
    /// Optional filter: only return starting points for this repository URL.
    pub repo_url: Option<String>,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// Create a new starting point.
///
/// `POST /api/v1/starting-points`
///
/// Depending on the `kind` field in the request body, this handler delegates
/// to `create_clean_clone`, `create_clean_build`, or `capture_dirty` on the
/// underlying [`StartingPointProvider`].
pub async fn create_starting_point(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Json(request): Json<CreateStartingPointRequest>,
) -> ServerResult<Json<StartingPointResponse>> {
    let provider = get_provider(&state)?;
    let kind = parse_kind(&request.kind)?;
    if tenant_supplied_repo_url_forbidden(&state, &request.repo_url) {
        tracing::warn!(
            repo_url = %request.repo_url,
            "rejected tenant-supplied starting-point server-local repo_url in multi-tenant mode"
        );
        return Err(ServerError::BadRequest(
            "tenant-supplied starting-point repo URLs must use a recognised remote scheme \
             (http(s)://, ssh://, git://, or user@host:path) in multi-tenant mode"
                .to_string(),
        ));
    }
    if tenant_supplied_build_command_forbidden(&state, kind, request.build_command.as_deref()) {
        tracing::warn!(
            "rejected tenant-supplied starting-point build command in multi-tenant mode"
        );
        return Err(ServerError::BadRequest(
            "tenant-supplied starting-point build commands are not allowed in multi-tenant mode"
                .to_string(),
        ));
    }

    info!(
        repo_url = %request.repo_url,
        commit = ?request.commit,
        kind = %request.kind,
        "creating starting point"
    );

    // Default commit to "HEAD" when not specified — the provider is expected
    // to resolve HEAD to the actual commit hash when performing the checkout.
    let commit = request.commit.as_deref().unwrap_or("HEAD");

    let sp = match kind {
        StartingPointKind::CleanClone => {
            provider.create_clean_clone(&request.repo_url, commit).await
        }
        StartingPointKind::CleanBuild => {
            let build_config = BuildConfig {
                build_command: request.build_command.unwrap_or_default(),
                ..Default::default()
            };
            provider.create_clean_build(&request.repo_url, commit, &build_config).await
        }
        StartingPointKind::Dirty => {
            // Dirty capture requires an existing workspace — expose the
            // repo_url as the workspace exec path for now. Full dirty-capture
            // support (which needs a PreparedWorkspace handle) will be added
            // in a future milestone when the REST API supports session-scoped
            // workspace references.
            return Err(ServerError::BadRequest(
                "creating dirty starting points via REST is not yet supported; \
                 use the CLI or SDK to capture a dirty workspace"
                    .to_string(),
            ));
        }
    }
    .map_err(|e| {
        tracing::error!(error = %e, "failed to create starting point");
        ServerError::Internal(format!("failed to create starting point: {e}"))
    })?;

    state.starting_point_ownership.register(sp.id.as_str(), &tenant_ctx).await;

    debug!(id = %sp.id, "starting point created");
    Ok(Json(to_response(&sp)))
}

/// List starting points, optionally filtered by repository URL.
///
/// `GET /api/v1/starting-points`
///
/// When `?repo_url=<url>` is provided, only starting points for that
/// repository are returned. When omitted, starting points across all
/// repositories are returned by iterating the storage stats to discover
/// known repository URLs.
pub async fn list_starting_points(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Query(query): Query<ListStartingPointsQuery>,
) -> ServerResult<Json<ListStartingPointsResponse>> {
    let provider = get_provider(&state)?;

    let starting_points = if let Some(ref repo_url) = query.repo_url {
        // Filtered: list starting points for a specific repository.
        provider
            .list(repo_url)
            .await
            .map_err(|e| ServerError::Internal(format!("failed to list starting points: {e}")))?
    } else {
        // Unfiltered: discover all known repository URLs from storage stats,
        // then aggregate their starting points.
        let stats = provider
            .storage_stats()
            .await
            .map_err(|e| ServerError::Internal(format!("failed to get storage stats: {e}")))?;

        let mut all = Vec::new();
        for repo_stats in &stats.per_repo {
            let mut repo_sps = provider.list(&repo_stats.repo_url).await.map_err(|e| {
                ServerError::Internal(format!("failed to list starting points: {e}"))
            })?;
            all.append(&mut repo_sps);
        }
        // Sort all results newest-first (each per-repo list is already sorted,
        // but the combined list needs re-sorting).
        all.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        all
    };

    let mut responses = Vec::new();
    for sp in &starting_points {
        if state
            .starting_point_ownership
            .is_visible_to_tenant(
                sp.id.as_str(),
                &tenant_ctx,
                allow_unregistered_starting_points(&state),
            )
            .await
        {
            responses.push(to_response(sp));
        }
    }
    let count = responses.len();

    Ok(Json(ListStartingPointsResponse {
        starting_points: responses,
        count,
    }))
}

/// Get a specific starting point by ID.
///
/// `GET /api/v1/starting-points/:id`
pub async fn get_starting_point(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Path(id): Path<String>,
) -> ServerResult<Json<StartingPointResponse>> {
    let provider = get_provider(&state)?;

    if !state
        .starting_point_ownership
        .is_visible_to_tenant(&id, &tenant_ctx, allow_unregistered_starting_points(&state))
        .await
    {
        return Err(ServerError::NotFound(format!(
            "starting point not found: {id}"
        )));
    }

    let sp_id = StartingPointId::new(id.clone());
    let sp = provider.get(&sp_id).await.map_err(|e| {
        // Distinguish "not found" from other errors by checking the message.
        if e.to_string().contains("not found") {
            ServerError::NotFound(format!("starting point not found: {id}"))
        } else {
            ServerError::Internal(format!("failed to get starting point: {e}"))
        }
    })?;

    Ok(Json(to_response(&sp)))
}

/// Delete a starting point and reclaim storage.
///
/// `DELETE /api/v1/starting-points/:id`
pub async fn delete_starting_point(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Path(id): Path<String>,
) -> ServerResult<Json<serde_json::Value>> {
    let provider = get_provider(&state)?;

    if !state
        .starting_point_ownership
        .is_visible_to_tenant(&id, &tenant_ctx, allow_unregistered_starting_points(&state))
        .await
    {
        return Err(ServerError::NotFound(format!(
            "starting point not found: {id}"
        )));
    }

    let sp_id = StartingPointId::new(id.clone());

    info!(id = %id, "deleting starting point");

    provider.delete(&sp_id).await.map_err(|e| {
        if e.to_string().contains("not found") {
            ServerError::NotFound(format!("starting point not found: {id}"))
        } else {
            ServerError::Internal(format!("failed to delete starting point: {e}"))
        }
    })?;

    state.starting_point_ownership.unregister(&id).await;

    debug!(id = %id, "starting point deleted");
    Ok(Json(serde_json::json!({ "deleted": id })))
}

/// List in-flight and last-result status for tracked-ref branch maintenance.
///
/// `GET /api/v1/starting-points/branch-maintenance/status`
pub async fn branch_maintenance_status(
    State(state): State<AppState>,
) -> ServerResult<Json<BranchMaintenanceStatusResponse>> {
    let service = get_branch_maintenance_service(&state)?;
    let configured_tracked_refs = configured_branch_maintenance_refs(&state)?;
    let statuses = service.all_statuses().await;
    Ok(Json(BranchMaintenanceStatusResponse {
        configured_tracked_refs,
        count: statuses.len(),
        statuses,
    }))
}

/// Trigger a manual or explicit branch-maintenance refresh.
///
/// `POST /api/v1/starting-points/branch-maintenance/refresh`
pub async fn trigger_branch_maintenance_refresh(
    State(state): State<AppState>,
    request: Option<Json<BranchMaintenanceRefreshRequest>>,
) -> ServerResult<Json<BranchMaintenanceRefreshResponse>> {
    let service = get_branch_maintenance_service(&state)?;
    let request = request.map(|Json(request)| request);
    let tracked_refs = branch_maintenance_refs_for_request(&state, request.as_ref())?;
    let trigger = request
        .as_ref()
        .and_then(|request| request.trigger)
        .unwrap_or(RefreshTrigger::Manual);
    let refreshes = service.refresh_tracked_refs(&tracked_refs, trigger).await;
    Ok(Json(BranchMaintenanceRefreshResponse {
        count: refreshes.len(),
        refreshes,
    }))
}

/// Trigger branch maintenance from a repository webhook.
///
/// `POST /api/v1/starting-points/branch-maintenance/webhook`
pub async fn trigger_branch_maintenance_webhook(
    State(state): State<AppState>,
    request: Option<Json<BranchMaintenanceRefreshRequest>>,
) -> ServerResult<Json<BranchMaintenanceRefreshResponse>> {
    let service = get_branch_maintenance_service(&state)?;
    let request = request.map(|Json(request)| request);
    let tracked_refs = branch_maintenance_refs_for_request(&state, request.as_ref())?;
    let refreshes = service.refresh_tracked_refs(&tracked_refs, RefreshTrigger::Webhook).await;
    Ok(Json(BranchMaintenanceRefreshResponse {
        count: refreshes.len(),
        refreshes,
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        BranchMaintenanceRefreshRequest, branch_maintenance_status, is_recognised_remote_repo_url,
        trigger_branch_maintenance_refresh,
    };
    use crate::{
        config::ServerConfig, error::ServerError, mock_dependencies::MockServerDependencies,
        state::default_branch_maintenance_service,
    };
    use ah_config_types::starting_point::{
        StartingPointConfig, TrackedExecutionEnvironmentConfig, TrackedRefConfig,
    };
    use ah_starting_point::branch_maintenance::{
        BranchMaintenanceError, BranchMaintenanceKey, BranchMaintenanceOutcome,
        BranchMaintenanceService, BranchRefResolver, Layer4ArtifactBuilder, Layer4ArtifactCatalog,
        Layer4ArtifactSummary, Layer4BuildRequest, RefreshTrigger,
    };
    use async_trait::async_trait;
    use axum::{Json, extract::State};
    use chrono::{DateTime, Utc};
    use std::{sync::Arc, time::Duration};
    use tokio::sync::Mutex;

    #[test]
    fn remote_repo_url_accepts_well_known_schemes() {
        for url in [
            "https://github.com/example/repo.git",
            "http://example.com/repo.git",
            "git://example.com/repo.git",
            "ssh://git@example.com/repo.git",
            "memory://tenant/repo",
            "git@github.com:example/repo.git",
        ] {
            assert!(
                is_recognised_remote_repo_url(url),
                "expected {url:?} to be treated as a remote repo URL"
            );
        }
    }

    #[test]
    fn remote_repo_url_rejects_server_local_paths() {
        for url in [
            "",
            "   ",
            "/etc/passwd",
            "/home/another-tenant/private-repo",
            "./local-repo",
            "../escape",
            "repo",
            "C:\\Users\\victim\\repo",
            "file:///etc/passwd",
            "file:/etc/passwd",
            "FILE:///etc/passwd",
            "File:/etc/passwd",
        ] {
            assert!(
                !is_recognised_remote_repo_url(url),
                "expected {url:?} to be rejected as a server-local path"
            );
        }
    }

    #[test]
    fn remote_repo_url_rejects_pathy_colons_without_user_host() {
        // Absolute POSIX paths with a literal colon must not be mistaken for
        // SCP-style remotes.
        assert!(!is_recognised_remote_repo_url("/etc:passwd"));
        // SCP form requires both `@` and a hostname before the colon.
        assert!(!is_recognised_remote_repo_url("host:path"));
    }

    #[tokio::test]
    async fn branch_maintenance_refresh_uses_configured_refs_when_body_omits_filter() {
        let configured = tracked_ref("configured", "memory://configured", "refs/heads/main");
        let supplied = tracked_ref("supplied", "memory://supplied", "refs/heads/main");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let state = branch_maintenance_state(
            vec![configured.clone()],
            Arc::new(test_branch_maintenance_service(Arc::clone(&captured))),
        )
        .await;

        let Json(response) = trigger_branch_maintenance_refresh(
            State(state),
            Some(Json(BranchMaintenanceRefreshRequest {
                tracked_refs: None,
                trigger: Some(RefreshTrigger::Manual),
            })),
        )
        .await
        .expect("refresh should use configured refs");

        assert_eq!(response.count, 1);
        assert_eq!(response.refreshes[0].key.project, configured.project);
        let requests = captured.lock().await;
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].key.project, configured.project);
        assert_ne!(requests[0].key.project, supplied.project);
    }

    #[tokio::test]
    async fn branch_maintenance_refresh_rejects_unconfigured_request_ref() {
        let configured = tracked_ref("configured", "memory://configured", "refs/heads/main");
        let supplied = tracked_ref("supplied", "memory://supplied", "refs/heads/main");
        let state = branch_maintenance_state(
            vec![configured],
            Arc::new(test_branch_maintenance_service(Arc::new(Mutex::new(
                Vec::new(),
            )))),
        )
        .await;

        let err = trigger_branch_maintenance_refresh(
            State(state),
            Some(Json(BranchMaintenanceRefreshRequest {
                tracked_refs: Some(vec![supplied]),
                trigger: Some(RefreshTrigger::Manual),
            })),
        )
        .await
        .expect_err("unconfigured caller-supplied refs must be rejected");

        match err {
            ServerError::BadRequest(message) => {
                assert!(message.contains("is not configured on this server"));
            }
            other => panic!("expected bad request, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn branch_maintenance_status_returns_configured_refs() {
        let configured = tracked_ref("configured", "memory://configured", "refs/heads/main");
        let state = branch_maintenance_state(
            vec![configured.clone()],
            default_branch_maintenance_service(),
        )
        .await;

        let Json(response) = branch_maintenance_status(State(state))
            .await
            .expect("status should succeed with configured refs");

        assert_eq!(response.configured_tracked_refs, vec![configured]);
        assert_eq!(response.count, 0);
        assert!(response.statuses.is_empty());
    }

    #[tokio::test]
    async fn m66_branch_maintenance_status_exposes_build_progress_and_artifact() {
        let configured = tracked_ref("configured", "memory://configured", "refs/heads/main");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let state = branch_maintenance_state(
            vec![configured.clone()],
            Arc::new(test_branch_maintenance_service(Arc::clone(&captured))),
        )
        .await;

        let Json(refresh) = trigger_branch_maintenance_refresh(State(state.clone()), None)
            .await
            .expect("manual refresh should build a Layer-4 artifact");
        assert_eq!(refresh.count, 1);
        assert_eq!(
            refresh.refreshes[0]
                .status
                .last_result
                .as_ref()
                .expect("refresh result")
                .outcome,
            BranchMaintenanceOutcome::Built
        );

        let Json(status) = branch_maintenance_status(State(state))
            .await
            .expect("status should expose last build result");
        assert_eq!(status.configured_tracked_refs, vec![configured]);
        assert_eq!(status.count, 1);
        let result = status.statuses[0].last_result.as_ref().expect("status last result");
        assert_eq!(result.outcome, BranchMaintenanceOutcome::Built);
        assert_eq!(result.resolved_source_commit.as_deref(), Some("commit-1"));
        assert_eq!(
            result.artifact.as_ref().expect("status artifact").artifact_identity,
            "artifact:configured"
        );
        assert!(
            status.statuses[0].in_flight.is_none(),
            "completed refresh should clear in-flight status while retaining the build result"
        );
    }

    #[tokio::test]
    async fn branch_maintenance_refresh_rejects_empty_server_configuration() {
        let state =
            branch_maintenance_state(Vec::new(), default_branch_maintenance_service()).await;

        let err = trigger_branch_maintenance_refresh(State(state), None)
            .await
            .expect_err("empty server config should fail clearly");

        match err {
            ServerError::BadRequest(message) => {
                assert!(message.contains("no configured tracked refs"));
            }
            other => panic!("expected bad request, got {other:?}"),
        }
    }

    async fn branch_maintenance_state(
        tracked_refs: Vec<TrackedRefConfig>,
        service: Arc<BranchMaintenanceService>,
    ) -> crate::state::AppState {
        let config = ServerConfig {
            starting_point: Some(StartingPointConfig {
                tracked_refs: Some(tracked_refs.clone()),
                ..StartingPointConfig::default()
            }),
            ..ServerConfig::default()
        };
        let deps = MockServerDependencies::new(config.clone()).await.expect("mock dependencies");
        let mut state = deps.into_state();
        state.branch_maintenance_service = Some(service);
        state.branch_maintenance_tracked_refs = Arc::new(tracked_refs);
        state
    }

    fn tracked_ref(project: &str, repo_url: &str, ref_name: &str) -> TrackedRefConfig {
        TrackedRefConfig {
            project: project.to_string(),
            repo_url: repo_url.to_string(),
            ref_name: ref_name.to_string(),
            execution_environments: vec![TrackedExecutionEnvironmentConfig {
                kind: "local-host".to_string(),
                name: "host".to_string(),
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
                artifact_kind: "filesystem-snapshot".to_string(),
            }],
            refresh_cadence: None,
            stale_after: None,
            retention: None,
        }
    }

    fn test_branch_maintenance_service(
        captured: Arc<Mutex<Vec<Layer4BuildRequest>>>,
    ) -> BranchMaintenanceService {
        BranchMaintenanceService::new(
            Arc::new(StaticResolver),
            Arc::new(EmptyCatalog),
            Arc::new(CapturingBuilder { captured }),
        )
    }

    struct StaticResolver;

    #[async_trait]
    impl BranchRefResolver for StaticResolver {
        async fn fetch_and_resolve(
            &self,
            _repo_url: &str,
            _ref_name: &str,
        ) -> Result<String, BranchMaintenanceError> {
            Ok("commit-1".to_string())
        }
    }

    struct EmptyCatalog;

    #[async_trait]
    impl Layer4ArtifactCatalog for EmptyCatalog {
        async fn find_valid_artifact(
            &self,
            _key: &BranchMaintenanceKey,
            _resolved_source_commit: &str,
            _stale_after: Duration,
            _now: DateTime<Utc>,
        ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError> {
            Ok(None)
        }

        async fn latest_valid_artifact(
            &self,
            _key: &BranchMaintenanceKey,
        ) -> Result<Option<Layer4ArtifactSummary>, BranchMaintenanceError> {
            Ok(None)
        }
    }

    struct CapturingBuilder {
        captured: Arc<Mutex<Vec<Layer4BuildRequest>>>,
    }

    #[async_trait]
    impl Layer4ArtifactBuilder for CapturingBuilder {
        async fn build_layer4_artifact(
            &self,
            request: Layer4BuildRequest,
        ) -> Result<Layer4ArtifactSummary, BranchMaintenanceError> {
            self.captured.lock().await.push(request.clone());
            Ok(Layer4ArtifactSummary {
                artifact_identity: format!("artifact:{}", request.key.project),
                resolved_source_commit: request.resolved_source_commit,
                source_ref: Some(request.key.ref_name),
                created_at: Utc::now(),
            })
        }
    }
}
