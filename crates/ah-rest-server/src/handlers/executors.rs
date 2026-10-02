// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor management REST API endpoints (M12.3)
//!
//! This module provides endpoints for querying executor fleet availability
//! and validating fleet configurations before task creation.
//!
//! # Endpoints
//!
//! - `GET /api/v1/executors/fleet-availability` - Returns current executor
//!   availability grouped by operating system.
//!
//! - `POST /api/v1/executors/fleet-availability/check` - Validates whether a
//!   fleet configuration can be satisfied with current availability.
//!
//! # Integration
//!
//! These endpoints integrate with the `HostRegistry` trait from
//! `fleet_assignment.rs`. Currently, a `MockHostRegistry` is used for testing.
//! In production, this will be replaced with the real QUIC executor registry.
//!
//! See: specs/Multi-OS-Testing.md

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::fleet_assignment::{AvailableHost, HostRegistry, MockHostRegistry, assign_fleet};
use crate::state::AppState;
use ah_domain_types::OperatingSystem;
use ah_local_db::{DEFAULT_CELL_ID, ExecutorGatewayStore, TeamContext, TenantContext};
use ah_rest_api_contract::{
    ExecutorSummaryResponse, FleetAvailabilityCheckRequest, FleetAvailabilityCheckResponse,
    FleetAvailabilityQuery, FleetAvailabilityResponse, OsAvailability, OsExecutorCount,
};
use axum::{
    Json,
    extract::{Extension, Query, State},
};
use std::collections::HashMap;
use tracing::debug;

// =============================================================================
// Host Registry Provider
// =============================================================================

/// Get the host registry from AppState for fleet availability queries.
///
/// Returns a reference to the dynamic host registry, which is pre-populated
/// with standard multi-OS hosts by default and can be updated at runtime.
fn get_host_registry(state: &AppState) -> &dyn HostRegistry {
    state.host_registry.as_ref()
}

fn tenant_visible_host(host: &AvailableHost, state: &AppState, tenant_ctx: &TenantContext) -> bool {
    state.config.deployment_mode == DeploymentMode::SingleUser
        || host.org_id.as_deref() == Some(tenant_ctx.org_id().as_str())
}

fn available_hosts_for_request(state: &AppState, tenant_ctx: &TenantContext) -> Vec<AvailableHost> {
    get_host_registry(state)
        .get_available_hosts()
        .into_iter()
        .filter(|host| tenant_visible_host(host, state, tenant_ctx))
        .collect()
}

fn all_hosts_for_request(state: &AppState, tenant_ctx: &TenantContext) -> Vec<AvailableHost> {
    state
        .host_registry
        .get_all_hosts()
        .into_iter()
        .filter(|host| tenant_visible_host(host, state, tenant_ctx))
        .collect()
}

// =============================================================================
// Availability Aggregation
// =============================================================================

/// Aggregate available hosts into per-OS availability statistics.
///
/// This function groups hosts by OS and counts total vs available hosts.
/// It handles filtering based on query parameters (OS filter, status filter).
///
/// # Arguments
///
/// * `hosts` - List of all hosts from the registry
/// * `query` - Optional filter parameters
///
/// # Returns
///
/// A `FleetAvailabilityResponse` with per-OS breakdown and aggregate totals.
pub fn aggregate_availability(
    hosts: &[AvailableHost],
    query: &FleetAvailabilityQuery,
) -> FleetAvailabilityResponse {
    // Initialize per-OS accumulators
    let mut linux = OsAvailability::new(OperatingSystem::Linux);
    let mut macos = OsAvailability::new(OperatingSystem::Macos);
    let mut windows = OsAvailability::new(OperatingSystem::Windows);

    // Parse OS filter if provided
    let os_filter: Option<OperatingSystem> = query.os.as_ref().and_then(|os_str| {
        match os_str.to_lowercase().as_str() {
            "linux" => Some(OperatingSystem::Linux),
            "macos" | "darwin" => Some(OperatingSystem::Macos),
            "windows" => Some(OperatingSystem::Windows),
            _ => None, // Unknown OS filter is ignored
        }
    });

    // Parse status filter if provided
    let status_filter: Option<bool> = query.status.as_ref().map(|status_str| {
        match status_str.to_lowercase().as_str() {
            "available" => true,
            "unavailable" => false,
            _ => true, // Default to available for unknown values
        }
    });

    // Aggregate hosts by OS
    for host in hosts {
        // Apply OS filter
        if let Some(ref filter_os) = os_filter {
            if host.os != *filter_os {
                continue;
            }
        }

        // Apply status filter
        if let Some(filter_available) = status_filter {
            if host.available != filter_available {
                continue;
            }
        }

        // Add to appropriate OS bucket
        match host.os {
            OperatingSystem::Linux => linux.add_host(&host.name, host.available),
            OperatingSystem::Macos => macos.add_host(&host.name, host.available),
            OperatingSystem::Windows => windows.add_host(&host.name, host.available),
        }
    }

    // Build response with non-empty OS entries only
    let mut response = FleetAvailabilityResponse::new();

    // Add all OS entries (even empty ones for completeness), or filter based on query.
    // Include an OS if:
    // - No filter is set and the OS has hosts, OR
    // - The filter matches this OS (always include, even if empty, to show the filter worked)
    let should_include_linux =
        (os_filter.is_none() && linux.total > 0) || os_filter == Some(OperatingSystem::Linux);
    let should_include_macos =
        (os_filter.is_none() && macos.total > 0) || os_filter == Some(OperatingSystem::Macos);
    let should_include_windows =
        (os_filter.is_none() && windows.total > 0) || os_filter == Some(OperatingSystem::Windows);

    if should_include_linux {
        response.add_os(linux);
    }
    if should_include_macos {
        response.add_os(macos);
    }
    if should_include_windows {
        response.add_os(windows);
    }

    response
}

// =============================================================================
// Fleet Availability Endpoints
// =============================================================================

/// Get current executor fleet availability.
///
/// GET /api/v1/executors/fleet-availability
///
/// Returns current executor availability grouped by operating system.
/// Supports filtering by OS, status, and tags.
///
/// # Query Parameters
///
/// - `os` - Filter by operating system (linux, macos, windows)
/// - `status` - Filter by availability status (available, unavailable)
/// - `tag` - Filter by host tag (not yet implemented)
///
/// # Response
///
/// Returns a `FleetAvailabilityResponse` containing:
/// - `totalHosts` - Total number of registered hosts
/// - `availableHosts` - Number of hosts currently available
/// - `byOs` - Per-OS availability breakdown with host lists
#[utoipa::path(
    get,
    path = "/api/v1/executors/fleet-availability",
    params(
        ("os" = Option<String>, Query, description = "Filter by OS"),
        ("status" = Option<String>, Query, description = "Filter by status"),
        ("tag" = Option<String>, Query, description = "Filter by tag")
    ),
    responses(
        (status = 200, description = "Fleet availability", body = FleetAvailabilityResponse),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn get_fleet_availability(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<FleetAvailabilityQuery>,
) -> ServerResult<Json<FleetAvailabilityResponse>> {
    debug!(
        os_filter = ?query.os,
        status_filter = ?query.status,
        tag_filter = ?query.tag,
        "Querying fleet availability"
    );

    // Get all hosts (including unavailable ones for total counts)
    // Note: MockHostRegistry.get_available_hosts() only returns available hosts,
    // so we need to get the full list for accurate statistics.
    // For now, we work with available hosts only.
    let available_hosts = available_hosts_for_request(&state, &tenant_ctx);

    // Aggregate availability by OS
    let response = aggregate_availability(&available_hosts, &query);

    debug!(
        total_hosts = response.total_hosts,
        available_hosts = response.available_hosts,
        os_count = response.by_os.len(),
        "Fleet availability computed"
    );

    Ok(Json(response))
}

/// Check if a fleet configuration can be satisfied.
///
/// POST /api/v1/executors/fleet-availability/check
///
/// Validates whether the specified fleet configuration can be satisfied
/// with currently available executors. If satisfied, returns a proposed
/// host assignment. Otherwise, returns details about unmet requirements.
///
/// # Request Body
///
/// A `FleetAvailabilityCheckRequest` containing the fleet configuration to validate.
///
/// # Response
///
/// Returns a `FleetAvailabilityCheckResponse` containing:
/// - `satisfied` - Whether the requirements can be met
/// - `proposedAssignment` - Host assignment if satisfied (leader + followers)
/// - `unmetRequirements` - Error details if not satisfied
#[utoipa::path(
    post,
    path = "/api/v1/executors/fleet-availability/check",
    request_body = FleetAvailabilityCheckRequest,
    responses(
        (status = 200, description = "Fleet availability check result", body = FleetAvailabilityCheckResponse),
        (status = 400, description = "Invalid fleet configuration"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn check_fleet_availability(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<FleetAvailabilityCheckRequest>,
) -> ServerResult<Json<FleetAvailabilityCheckResponse>> {
    debug!(
        fleet_mode = ?request.fleet.mode,
        "Checking fleet availability"
    );

    // Validate fleet configuration first
    request.fleet.validate_config().map_err(|e| {
        tracing::warn!(error = %e, "Fleet configuration validation failed");
        ServerError::BadRequest(format!("Invalid fleet configuration: {}", e))
    })?;

    let available_hosts = available_hosts_for_request(&state, &tenant_ctx);
    let registry = MockHostRegistry::new(available_hosts);

    // Attempt fleet assignment
    match assign_fleet(&request.fleet, &registry) {
        Ok(assignment) => {
            debug!(
                leader = %assignment.leader.name,
                follower_count = assignment.followers.len(),
                "Fleet requirements satisfied"
            );

            Ok(Json(FleetAvailabilityCheckResponse {
                satisfied: true,
                proposed_assignment: Some(assignment),
                unmet_requirements: None,
            }))
        }
        Err(err) => {
            debug!(
                error = %err,
                "Fleet requirements cannot be satisfied"
            );

            Ok(Json(FleetAvailabilityCheckResponse {
                satisfied: false,
                proposed_assignment: None,
                unmet_requirements: Some(err.to_requirements_error()),
            }))
        }
    }
}

// =============================================================================
// Executor Summary Endpoint (M12)
// =============================================================================

/// Get executor summary for dashboard badge.
///
/// GET /api/v1/executors/summary
///
/// Returns per-OS counts and totals for the WebUI executor badge.
/// This endpoint returns all registered hosts (including unavailable ones)
/// to provide accurate total vs available counts.
#[utoipa::path(
    get,
    path = "/api/v1/executors/summary",
    responses(
        (status = 200, description = "Executor summary", body = ExecutorSummaryResponse),
    )
)]
pub async fn get_executor_summary(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<ExecutorSummaryResponse>> {
    let all_hosts = all_hosts_for_request(&state, &tenant_ctx);

    let mut total = 0usize;
    let mut available = 0usize;
    let mut by_os: HashMap<String, OsExecutorCount> = HashMap::new();

    for host in &all_hosts {
        total += 1;
        if host.available {
            available += 1;
        }

        let os_key = format!("{:?}", host.os).to_lowercase();
        let entry = by_os.entry(os_key).or_insert(OsExecutorCount {
            total: 0,
            available: 0,
        });
        entry.total += 1;
        if host.available {
            entry.available += 1;
        }
    }

    // A hosted REST replica does not own the long-lived QUIC connections, so
    // its in-memory host registry cannot describe operator-supplied executors.
    // Fold in the same durable, live-SVID gateway authority used by placement
    // and the full inventory endpoint. Unknown OS is deliberate: gateway
    // ownership does not yet persist the executor's display-only Hello labels.
    if state.config.deployment_mode == DeploymentMode::MultiTenant
        && state.config.platform.enabled
        && state.config.platform.byo_executor_enabled
    {
        let org_id = team_ctx.org_id().as_str();
        let team_id = team_ctx.team().map(|team| team.as_str());
        let summary_unavailable = |error: String| {
            tracing::error!(
                org_id,
                team_id = team_id.unwrap_or("<org-level>"),
                error = %error,
                "hosted BYO executor summary authority is unavailable"
            );
            ServerError::Internal(
                "Hosted BYO executor summary is temporarily unavailable".to_string(),
            )
        };
        // In the caller's signed org transaction: the team predicate reads the
        // forced-RLS `executor_team_authorizations` (see
        // `ExecutorGatewayStore::list_active_for_team_on`).
        let mut tx = state
            .db
            .begin_tenant_tx(org_id)
            .await
            .map_err(|error| summary_unavailable(error.to_string()))?;
        let gateways = ExecutorGatewayStore::list_active_for_team_on(
            &mut tx,
            DEFAULT_CELL_ID,
            org_id,
            team_id,
            chrono::Utc::now().timestamp(),
        )
        .await
        .map_err(|error| summary_unavailable(error.to_string()))?;
        tx.commit().await.map_err(|error| summary_unavailable(error.to_string()))?;
        let registry_ids: std::collections::HashSet<&str> =
            all_hosts.iter().map(|host| host.name.as_str()).collect();
        for gateway in gateways {
            if registry_ids.contains(gateway.executor_id.as_str()) {
                continue;
            }
            total += 1;
            available += 1;
            let entry = by_os.entry("unknown".to_string()).or_insert(OsExecutorCount {
                total: 0,
                available: 0,
            });
            entry.total += 1;
            entry.available += 1;
        }
    }

    debug!(
        total,
        available,
        os_count = by_os.len(),
        "Executor summary computed"
    );

    Ok(Json(ExecutorSummaryResponse {
        total,
        available,
        by_os,
    }))
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_assignment::MockHostRegistry;
    use ah_rest_api_contract::{FleetConfig, FleetShape, OsRequirement};

    // =========================================================================
    // Unit Tests: Availability Aggregation
    // =========================================================================

    /// Verifies that hosts are correctly aggregated by OS.
    #[test]
    fn test_aggregate_availability_by_os() {
        let hosts = vec![
            AvailableHost::new("linux-01", OperatingSystem::Linux),
            AvailableHost::new("linux-02", OperatingSystem::Linux),
            AvailableHost::new("macos-01", OperatingSystem::Macos),
            AvailableHost::new("windows-01", OperatingSystem::Windows),
        ];

        let query = FleetAvailabilityQuery::default();
        let response = aggregate_availability(&hosts, &query);

        assert_eq!(response.total_hosts, 4);
        assert_eq!(response.available_hosts, 4);
        assert_eq!(response.by_os.len(), 3);

        // Find Linux entry
        let linux = response.by_os.iter().find(|os| os.os == OperatingSystem::Linux).unwrap();
        assert_eq!(linux.total, 2);
        assert_eq!(linux.available, 2);
        assert_eq!(linux.hosts.len(), 2);

        // Find macOS entry
        let macos = response.by_os.iter().find(|os| os.os == OperatingSystem::Macos).unwrap();
        assert_eq!(macos.total, 1);
        assert_eq!(macos.available, 1);

        // Find Windows entry
        let windows = response.by_os.iter().find(|os| os.os == OperatingSystem::Windows).unwrap();
        assert_eq!(windows.total, 1);
        assert_eq!(windows.available, 1);
    }

    /// Verifies OS filter works correctly.
    #[test]
    fn test_aggregate_availability_os_filter() {
        let hosts = vec![
            AvailableHost::new("linux-01", OperatingSystem::Linux),
            AvailableHost::new("linux-02", OperatingSystem::Linux),
            AvailableHost::new("macos-01", OperatingSystem::Macos),
        ];

        let query = FleetAvailabilityQuery {
            os: Some("linux".to_string()),
            ..Default::default()
        };
        let response = aggregate_availability(&hosts, &query);

        // Should only include Linux hosts
        assert_eq!(response.total_hosts, 2);
        assert_eq!(response.available_hosts, 2);
        assert_eq!(response.by_os.len(), 1);
        assert_eq!(response.by_os[0].os, OperatingSystem::Linux);
    }

    /// Verifies status filter works correctly.
    #[test]
    fn test_aggregate_availability_status_filter() {
        let mut unavailable = AvailableHost::new("linux-02", OperatingSystem::Linux);
        unavailable.available = false;

        let hosts = vec![
            AvailableHost::new("linux-01", OperatingSystem::Linux),
            unavailable,
        ];

        // Filter for available only
        let query = FleetAvailabilityQuery {
            status: Some("available".to_string()),
            ..Default::default()
        };
        let response = aggregate_availability(&hosts, &query);

        assert_eq!(response.total_hosts, 1);
        assert_eq!(response.available_hosts, 1);
    }

    /// Verifies empty host list returns empty response.
    #[test]
    fn test_aggregate_availability_empty() {
        let hosts: Vec<AvailableHost> = vec![];
        let query = FleetAvailabilityQuery::default();
        let response = aggregate_availability(&hosts, &query);

        assert_eq!(response.total_hosts, 0);
        assert_eq!(response.available_hosts, 0);
        assert!(response.by_os.is_empty());
    }

    /// Verifies case-insensitive OS filter.
    #[test]
    fn test_aggregate_availability_os_filter_case_insensitive() {
        let hosts = vec![AvailableHost::new("macos-01", OperatingSystem::Macos)];

        // Test various case combinations
        for os_filter in ["macos", "MACOS", "MacOS", "darwin", "Darwin"] {
            let query = FleetAvailabilityQuery {
                os: Some(os_filter.to_string()),
                ..Default::default()
            };
            let response = aggregate_availability(&hosts, &query);
            assert_eq!(
                response.total_hosts, 1,
                "OS filter '{}' should match macOS",
                os_filter
            );
        }
    }

    // =========================================================================
    // Unit Tests: Fleet Shape Satisfaction Check
    // =========================================================================

    /// Verifies satisfaction check passes for valid configuration.
    #[test]
    fn test_shape_satisfaction_success() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::exact(1))
                .with_macos(OsRequirement::exact(1)),
        );

        let result = assign_fleet(&config, &registry);
        assert!(result.is_ok());

        let assignment = result.unwrap();
        assert_eq!(assignment.total_hosts(), 2);
    }

    /// Verifies satisfaction check fails for unsatisfiable configuration.
    #[test]
    fn test_shape_satisfaction_failure() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::multi_os(
            FleetShape::new().with_linux(OsRequirement::exact(10)), // Need 10 Linux, only have 2
        );

        let result = assign_fleet(&config, &registry);
        assert!(result.is_err());

        let err = result.unwrap_err();
        let req_err = err.to_requirements_error();
        assert!(!req_err.unmet.is_empty());
    }

    /// Verifies proposed assignment includes correct leader.
    #[test]
    fn test_shape_satisfaction_proposed_assignment() {
        let registry = MockHostRegistry::standard_multi_os();
        let config = FleetConfig::multi_os(
            FleetShape::new()
                .with_linux(OsRequirement::exact(2))
                .with_macos(OsRequirement::exact(1)),
        );

        let result = assign_fleet(&config, &registry);
        assert!(result.is_ok());

        let assignment = result.unwrap();
        // Default leader preference is Linux
        assert_eq!(assignment.leader.os, OperatingSystem::Linux);
        assert_eq!(assignment.followers.len(), 2);
    }

    // =========================================================================
    // Unit Tests: DynamicHostRegistry with Fleet Availability
    // =========================================================================

    /// Verifies that aggregate_availability works with DynamicHostRegistry hosts.
    #[test]
    fn test_aggregate_availability_dynamic_registry() {
        use crate::fleet_assignment::DynamicHostRegistry;

        let registry = DynamicHostRegistry::new();
        registry.register(AvailableHost::new("dyn-linux-01", OperatingSystem::Linux));
        registry.register(AvailableHost::new("dyn-macos-01", OperatingSystem::Macos));

        let hosts = registry.get_available_hosts();
        let query = FleetAvailabilityQuery::default();
        let response = aggregate_availability(&hosts, &query);

        assert_eq!(response.total_hosts, 2);
        assert_eq!(response.available_hosts, 2);
        assert_eq!(response.by_os.len(), 2);
    }

    /// Verifies that fleet check works against DynamicHostRegistry.
    #[test]
    fn test_fleet_check_dynamic_registry() {
        use crate::fleet_assignment::DynamicHostRegistry;

        let registry = DynamicHostRegistry::new();
        registry.register(AvailableHost::new("dyn-linux-01", OperatingSystem::Linux));

        let config = FleetConfig::multi_os(FleetShape::new().with_linux(OsRequirement::exact(1)));

        let result = assign_fleet(&config, &registry);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().total_hosts(), 1);
    }

    /// Verifies fleet check fails when DynamicHostRegistry is empty.
    #[test]
    fn test_fleet_check_empty_dynamic_registry() {
        use crate::fleet_assignment::DynamicHostRegistry;

        let registry = DynamicHostRegistry::new();

        let config = FleetConfig::multi_os(FleetShape::new().with_linux(OsRequirement::exact(1)));

        let result = assign_fleet(&config, &registry);
        assert!(result.is_err());
    }

    /// Verifies that unregistering a host from DynamicHostRegistry affects availability.
    #[test]
    fn test_fleet_availability_after_unregister() {
        use crate::fleet_assignment::DynamicHostRegistry;

        let registry = DynamicHostRegistry::with_standard_hosts();

        // Remove linux-02
        assert!(registry.unregister("linux-02"));

        let hosts = registry.get_available_hosts();
        let query = FleetAvailabilityQuery::default();
        let response = aggregate_availability(&hosts, &query);

        assert_eq!(response.total_hosts, 3); // Was 4, now 3
        let linux = response.by_os.iter().find(|os| os.os == OperatingSystem::Linux).unwrap();
        assert_eq!(linux.total, 1); // Was 2, now 1
    }

    // =========================================================================
    // Unit Tests: Executor Summary (M12)
    // =========================================================================

    /// Helper to build an ExecutorSummaryResponse from a DynamicHostRegistry.
    fn build_summary(
        registry: &crate::fleet_assignment::DynamicHostRegistry,
    ) -> ExecutorSummaryResponse {
        let all_hosts = registry.get_all_hosts();
        let mut total = 0usize;
        let mut available = 0usize;
        let mut by_os: HashMap<String, OsExecutorCount> = HashMap::new();

        for host in &all_hosts {
            total += 1;
            if host.available {
                available += 1;
            }
            let os_key = format!("{:?}", host.os).to_lowercase();
            let entry = by_os.entry(os_key).or_insert(OsExecutorCount {
                total: 0,
                available: 0,
            });
            entry.total += 1;
            if host.available {
                entry.available += 1;
            }
        }

        ExecutorSummaryResponse {
            total,
            available,
            by_os,
        }
    }

    /// Verifies summary returns correct per-OS counts with mixed availability.
    #[test]
    fn test_executor_summary_counts() {
        use crate::fleet_assignment::DynamicHostRegistry;

        let registry = DynamicHostRegistry::new();
        registry.register(AvailableHost::new("linux-01", OperatingSystem::Linux));
        registry.register(AvailableHost::new("linux-02", OperatingSystem::Linux));
        registry.register(AvailableHost::new("macos-01", OperatingSystem::Macos));

        // Make one host unavailable
        let mut unavailable = AvailableHost::new("windows-01", OperatingSystem::Windows);
        unavailable.available = false;
        registry.register(unavailable);

        let summary = build_summary(&registry);

        assert_eq!(summary.total, 4);
        assert_eq!(summary.available, 3);
        assert_eq!(summary.by_os.len(), 3);

        let linux = summary.by_os.get("linux").unwrap();
        assert_eq!(linux.total, 2);
        assert_eq!(linux.available, 2);

        let macos = summary.by_os.get("macos").unwrap();
        assert_eq!(macos.total, 1);
        assert_eq!(macos.available, 1);

        let windows = summary.by_os.get("windows").unwrap();
        assert_eq!(windows.total, 1);
        assert_eq!(windows.available, 0);
    }

    /// Verifies summary with empty registry returns zero counts.
    #[test]
    fn test_executor_summary_empty_registry() {
        use crate::fleet_assignment::DynamicHostRegistry;

        let registry = DynamicHostRegistry::new();
        let summary = build_summary(&registry);

        assert_eq!(summary.total, 0);
        assert_eq!(summary.available, 0);
        assert!(summary.by_os.is_empty());
    }

    /// Verifies pagination on executor list (unit-level logic test).
    #[test]
    fn test_executor_list_pagination_logic() {
        // Test the pagination math directly
        let all: Vec<u32> = (1..=10).collect();
        let page = 2u32;
        let per_page = 3u32;
        let start = ((page - 1) as usize) * (per_page as usize);
        let items: Vec<u32> = all.into_iter().skip(start).take(per_page as usize).collect();
        assert_eq!(items, vec![4, 5, 6]);
    }
}
