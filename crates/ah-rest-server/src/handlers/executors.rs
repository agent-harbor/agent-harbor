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
use ah_domain_types::executor_features::FeatureDescriptor;
use ah_domain_types::executor_features::capability_vocabulary;
use ah_local_db::{DEFAULT_CELL_ID, ExecutorGatewayStore, TeamContext, TenantContext};
use ah_rest_api_contract::{
    Executor, ExecutorCapabilities, ExecutorEntitlementDenial, ExecutorInventory,
    ExecutorSummaryResponse, FleetAvailabilityCheckRequest, FleetAvailabilityCheckResponse,
    FleetAvailabilityQuery, FleetAvailabilityResponse, FleetEntitlement,
    FleetServerExecutorSummary, OsAvailability, OsExecutorCount,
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
// Capability projection and entitlement (agentic-UX M9)
// =============================================================================

/// The entitlement verb a caller needs to enumerate a fleet, as the central
/// permission matrix names it.
///
/// `ViewOrg` and not `ManageExecutors`: reading what is in the fleet is
/// ordinary membership, and requiring an administrative verb to *look* would
/// make every agent caller an operator. Reported as a stable token so a
/// refusal tells the reader which verb to ask for.
pub const FLEET_VIEW_ENTITLEMENT: &str = "org.view";

/// Is this caller entitled to enumerate the fleet at all?
///
/// **Why this has to be answered here and not in the CLI.** An empty list and
/// a forbidden list are the same bytes, so a client cannot tell them apart
/// however carefully it words its output — the distinction has to exist at the
/// source or it does not exist. The two have opposite remedies (provision a
/// machine, versus obtain access), and this campaign's hosted-inventory issues
/// are what happens when a reader guesses which one they are looking at.
///
/// A missing role is **not** entitlement. `AuthenticatedTenantPrincipal`'s own
/// documentation states the rule this follows: "A missing role grants nothing:
/// single-user/local requests are assigned the explicit owner role above,
/// while an SDK or upstream context must not acquire organization-level
/// authority merely because no role was resolved."
///
/// Single-user mode is unconditionally entitled: there is one user and the
/// fleet is theirs.
#[must_use]
pub fn fleet_entitlement(mode: DeploymentMode, role: Option<&str>) -> FleetEntitlement {
    if mode == DeploymentMode::SingleUser {
        return FleetEntitlement::Entitled;
    }
    let entitled = role.is_some_and(|role| {
        ah_platform_api::middleware::role_grants(
            role,
            ah_platform_api::middleware::Permission::ViewOrg,
        ) || matches!(role, "admin" | "platform_admin")
    });
    if entitled {
        FleetEntitlement::Entitled
    } else {
        FleetEntitlement::NotEntitled {
            missing_entitlement: FLEET_VIEW_ENTITLEMENT.to_string(),
            role: role.map(str::to_string),
        }
    }
}

/// Who the caller is, for the per-executor entitlement decision.
///
/// A struct rather than five positional arguments because the three facts it
/// carries are all optional-ish and swapping two `Option<&str>` arguments is
/// a defect no compiler catches.
#[derive(Debug, Clone, Copy)]
pub struct FleetCaller<'a> {
    /// The deployment's tenancy model.
    pub mode: DeploymentMode,
    /// The organization the request is signed for.
    pub org_id: &'a str,
    /// The authenticated user, when one resolved.
    pub user_id: Option<&'a str>,
}

/// One executor's facts, as the entitlement decision needs them.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExecutorBinding<'a> {
    /// The organization the executor is bound to, when the server has
    /// durable evidence. `None` for the in-memory host-registry rows, which
    /// predate enrollment provenance.
    pub org_id: Option<&'a str>,
    /// The principal who self-enrolled this executor, when it is
    /// owner-scoped (`Executor-Enrollment.md` §2.4.5). `None` means the
    /// executor is not somebody's personal machine.
    pub owner_user_id: Option<&'a str>,
}

/// May this caller run work on this executor?
///
/// `Ok(())` is "yes"; the error names which of the three refusals applies, and
/// each one has a different remedy — which is the reason this returns a closed
/// enumeration rather than a bool.
///
/// The owner rule is the one the placement matcher already applies
/// (`OWNER_SCOPE_PREDICATE` in `ah_local_db::placement`): an executor someone
/// else self-enrolled is not a placement target for anybody else until its
/// owner widens it to a shared team. Reporting it here means an agent learns
/// that from the fleet listing instead of from a placement failure.
pub fn executor_use_entitlement(
    fleet: &FleetEntitlement,
    caller: FleetCaller<'_>,
    executor: ExecutorBinding<'_>,
) -> Result<(), ExecutorEntitlementDenial> {
    if !fleet.is_entitled() {
        return Err(ExecutorEntitlementDenial::NoFleetEntitlement);
    }
    if caller.mode == DeploymentMode::MultiTenant
        && executor.org_id.is_some_and(|org| org != caller.org_id)
    {
        return Err(ExecutorEntitlementDenial::OtherOrganization);
    }
    if let Some(owner) = executor.owner_user_id {
        // The caller is named the way the self-enroll mint named the owner
        // (`owner_principal`), as placement names it too. On a single-user
        // deployment a request with no user id (the owner key, a named key)
        // is the deployment owner, and the mint anchored the machines such a
        // request enrolls to the deployment's principal id; comparing the
        // raw `None` against that id told the owner its own machine was
        // somebody else's (Executor-Enrollment.md §2.4.5). A multi-tenant
        // caller with no user id stays `None` and is refused.
        let caller_principal =
            crate::handlers::executor_enrollment::owner_principal(caller.mode, caller.user_id);
        if caller_principal.as_deref() != Some(owner) {
            return Err(ExecutorEntitlementDenial::OwnedByAnotherPrincipal);
        }
    }
    Ok(())
}

/// Is `executor_id` an executor this caller may target?
///
/// **One authority, read by every route that accepts an executor target.**
/// The inventory a caller reads from `GET /api/v1/executors` is the union of
/// two sources — the in-memory host registry and the durable BYO gateway
/// leases — and a route that validated against only one of them would refuse a
/// target the caller had just been shown. That is the same class of confusion
/// M9 exists to remove, read from the other end, so the union is computed here
/// and not at each site.
///
/// Returns the canonical executor id on success.
pub async fn resolve_executor_target(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &TeamContext,
    executor_id: &str,
) -> ServerResult<String> {
    let executor_id = executor_id.trim();
    if executor_id.is_empty() {
        return Err(ServerError::BadRequest(
            "an executor target must not be empty".to_string(),
        ));
    }

    // 1. The in-memory host registry, under the same tenant-visibility rule
    //    the listing applies. This is the source a single-user deployment and
    //    the multi-OS fixtures answer from.
    if let Some(host) = state.host_registry.get_host(executor_id) {
        if tenant_visible_host(&host, state, tenant_ctx) {
            return Ok(host.name);
        }
    }

    // 2. The durable gateway authority, in the caller's signed org
    //    transaction — the same read hosted task placement performs.
    let org_id = tenant_ctx.org_id().as_str();
    let team_id = team_ctx.team().map(|team| team.as_str());
    let unavailable = |error: String| {
        tracing::error!(
            org_id,
            executor_id,
            error = %error,
            "executor-target authority is unavailable"
        );
        ServerError::ServiceUnavailable(
            "Executor placement authority is temporarily unavailable".to_string(),
        )
    };
    let mut tx = state
        .db
        .begin_tenant_tx(org_id)
        .await
        .map_err(|error| unavailable(error.to_string()))?;
    let active = ExecutorGatewayStore::active_for_team_on(
        &mut tx,
        DEFAULT_CELL_ID,
        org_id,
        team_id,
        chrono::Utc::now().timestamp(),
        Some(executor_id),
    )
    .await
    .map_err(|error| unavailable(error.to_string()))?;
    tx.commit().await.map_err(|error| unavailable(error.to_string()))?;
    match active {
        Some(active) => Ok(active.executor_id),
        // Named in the refusal, because "which executor" is the one fact the
        // caller can act on, and pointed at the command that answers it.
        None => Err(ServerError::BadRequest(format!(
            "Requested executor '{executor_id}' is not an executor you may use; \
             run `ah executor list` to see the ones you may"
        ))),
    }
}

/// Project an executor's platform labels and advertised features into the
/// shape an agent matches against.
///
/// **`os` and `arch` are `Option`, and that is the point of this function.**
/// The legacy inventory view writes the literal string `"unknown"` into both
/// for a hosted gateway row, because gateway ownership does not durably
/// persist the executor's Hello labels. A human reads `"unknown"` correctly; a
/// matcher asking "is this executor Linux?" reads it as "no", and a matcher
/// asking "what operating systems are in my fleet?" learns there is one called
/// unknown. An **absent** field is the only rendering of "we do not know" that
/// a machine cannot misread, so an unknown capability is omitted here rather
/// than spelled out.
#[must_use]
pub fn project_executor_capabilities(
    os: Option<&str>,
    arch: Option<&str>,
    features: &[FeatureDescriptor],
    entitlement: Result<(), ExecutorEntitlementDenial>,
) -> ExecutorCapabilities {
    // Normalize the two platform labels the same way, through one closure, so
    // the sentinels the registry and the gateway rows use cannot be treated as
    // real values by one field and not the other.
    let known = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("unknown"))
            .map(|value| value.to_lowercase())
    };
    let os = known(os);
    ExecutorCapabilities {
        snapshot_providers: capability_vocabulary::snapshot_providers(features),
        sandbox_profiles: capability_vocabulary::sandbox_profiles(os.as_deref(), features),
        arch: known(arch),
        os,
        entitled: entitlement.is_ok(),
        entitlement_reason: entitlement.err(),
    }
}

/// Assemble the discovery response, with the entitlement verdict that makes an
/// empty `items` legible.
///
/// Pagination is applied here rather than by the caller so that `total` is the
/// count *before* paging in every code path — a caller that asked for page 2
/// of an empty fleet must still be able to tell "empty" from "forbidden".
#[must_use]
pub fn executor_inventory(
    entitlement: FleetEntitlement,
    executors: Vec<Executor>,
    page: u32,
    per_page: u32,
) -> ExecutorInventory {
    // A caller who may not enumerate is told nothing about the fleet's size,
    // because `total` would leak exactly what the refusal withholds.
    let (items, total) = if entitlement.is_entitled() {
        let total = executors.len();
        let start = ((page.max(1) - 1) as usize) * (per_page as usize);
        (
            executors.into_iter().skip(start).take(per_page as usize).collect(),
            total,
        )
    } else {
        (Vec::new(), 0)
    };
    ExecutorInventory {
        items,
        total,
        page: page.max(1),
        per_page,
        entitlement,
    }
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

/// The `byOs` key of the executor summary for an executor known only from
/// its gateway lease: the operating system its advertised `os.*` feature
/// names (`capability_vocabulary::operating_system`, the projection the
/// inventory uses), else `unknown`.
fn gateway_summary_os(features: &[FeatureDescriptor]) -> String {
    capability_vocabulary::operating_system(features)
        .map(|os| os.trim().to_lowercase())
        .filter(|os| !os.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Get executor summary for dashboard badge.
///
/// GET /api/v1/executors/summary
///
/// Returns per-OS counts and totals for the WebUI executor badge.
/// This endpoint returns all registered hosts (including unavailable ones)
/// to provide accurate total vs available counts. On a daemon connected to
/// other servers it adds each one's own executors (DAPP-AREQ3), unless the
/// request asks for `scope=local`, which is how a daemon asks another server.
#[utoipa::path(
    get,
    path = "/api/v1/executors/summary",
    params(
        ("scope" = Option<String>, Query, description = "`local`: this server's own executors only, without its connected servers'")
    ),
    responses(
        (status = 200, description = "Executor summary", body = ExecutorSummaryResponse),
    )
)]
pub async fn get_executor_summary(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
    Query(query): Query<ExecutorSummaryQuery>,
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

    // The REST process's in-memory host registry cannot describe
    // operator-supplied executors: on a hosted deployment the long-lived QUIC
    // connections are owned by another process, and on a single-user hub
    // (`ah server start`) an executor enrolled through the enrollment daemon
    // holds a gateway lease but never joins the registry. Fold in the same
    // durable, live-SVID gateway authority used by placement and the full
    // inventory endpoint, wherever BYO executors are enabled — the gate the
    // inventory (`handlers::capabilities`) has used since Fleet Connect M2,
    // which Self-Hosted-Fleet M14 extends to the summary so the dashboard
    // badge counts the machines the listing shows. Each executor's OS is
    // projected from its advertised `os.*` feature (Self-Hosted-Fleet M4),
    // `unknown` when it advertised none.
    if state.config.platform.byo_executor_enabled {
        let org_id = team_ctx.org_id().as_str();
        let team_id = team_ctx.team().map(|team| team.as_str());
        let summary_unavailable = |error: String| {
            tracing::error!(
                org_id,
                team_id = team_id.unwrap_or("<org-level>"),
                error = %error,
                "BYO executor summary authority is unavailable"
            );
            ServerError::Internal("BYO executor summary is temporarily unavailable".to_string())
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
        let registry_ids: std::collections::HashSet<&str> =
            all_hosts.iter().map(|host| host.name.as_str()).collect();
        let mut gateway_os = Vec::new();
        for gateway in gateways {
            if registry_ids.contains(gateway.executor_id.as_str()) {
                continue;
            }
            // A feature inventory that cannot be read is reported as an
            // unknown OS rather than failing the badge: the executor is still
            // live and counted.
            let features: Vec<FeatureDescriptor> =
                ah_local_db::ExecutorFeaturesStore::list_for_executor_on(
                    &mut tx,
                    &gateway.executor_id,
                )
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(
                        executor_id = %gateway.executor_id,
                        error = %error,
                        "could not read this executor's advertised features; \
                         counting its OS as unknown"
                    );
                    Vec::new()
                });
            gateway_os.push(gateway_summary_os(&features));
        }
        tx.commit().await.map_err(|error| summary_unavailable(error.to_string()))?;
        for os_key in gateway_os {
            total += 1;
            available += 1;
            let entry = by_os.entry(os_key).or_insert(OsExecutorCount {
                total: 0,
                available: 0,
            });
            entry.total += 1;
            entry.available += 1;
        }
    }

    let mut summary = ExecutorSummaryResponse {
        total,
        available,
        by_os,
        servers: Vec::new(),
    };
    // DAPP-AREQ3: a daemon connected to other servers (the operator's hub)
    // adds each one's own summary, so the app's badge counts what the hub's
    // WebUI counts. Each server is asked for `scope=local`, its own executors
    // only, so two daemons connected to each other never ask each other in a
    // loop, and a server two of them share is counted once. A server that is
    // not online is listed at once with its state; the others are asked
    // concurrently, each within FLEET_SUMMARY_TIMEOUT, so an unreachable one
    // delays the badge by at most that.
    let fan_out = !query.is_local();
    if let Some(upstream) = state.config.fleet_upstream.get().filter(|_| fan_out) {
        let servers = upstream.servers();
        let replies = futures::future::join_all(servers.iter().map(|server| async {
            if server.state != "online" {
                return (
                    server.name.clone(),
                    Err(format!("the server is {}", server.state)),
                );
            }
            let reply = match tokio::time::timeout(
                FLEET_SUMMARY_TIMEOUT,
                upstream.executor_summary(&server.name),
            )
            .await
            {
                Ok(Ok(remote)) => Ok(remote),
                Ok(Err(error)) => Err(ServerError::from(error).to_string()),
                Err(_) => Err(format!(
                    "no answer within {} s",
                    FLEET_SUMMARY_TIMEOUT.as_secs()
                )),
            };
            (server.name.clone(), reply)
        }))
        .await;
        fold_fleet_summaries(&mut summary, replies);
    }

    debug!(
        total = summary.total,
        available = summary.available,
        os_count = summary.by_os.len(),
        servers = summary.servers.len(),
        "Executor summary computed"
    );

    Ok(Json(summary))
}

/// The query of `GET /api/v1/executors/summary`.
#[derive(Debug, Default, serde::Deserialize)]
pub struct ExecutorSummaryQuery {
    /// `local`: this server's own executors only (what a daemon asks a
    /// connected server for).
    #[serde(default)]
    pub scope: Option<String>,
}

impl ExecutorSummaryQuery {
    fn is_local(&self) -> bool {
        self.scope.as_deref().map(str::trim) == Some("local")
    }
}

/// How long the summary waits for each connected server's own summary.
const FLEET_SUMMARY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Add each connected server's summary to `summary` (DAPP-AREQ3): its counts
/// go into the totals and the per-OS breakdown, and it is listed under
/// `servers`, by name; a server that could not be asked is listed with its
/// error and counted nowhere. Each server was asked for `scope=local`, so
/// its counts are its own executors.
fn fold_fleet_summaries(
    summary: &mut ExecutorSummaryResponse,
    replies: Vec<(String, Result<ExecutorSummaryResponse, String>)>,
) {
    for (server, reply) in replies {
        match reply {
            Ok(remote) => {
                summary.total += remote.total;
                summary.available += remote.available;
                for (os, count) in &remote.by_os {
                    let entry = summary.by_os.entry(os.clone()).or_insert(OsExecutorCount {
                        total: 0,
                        available: 0,
                    });
                    entry.total += count.total;
                    entry.available += count.available;
                }
                summary.servers.push(FleetServerExecutorSummary {
                    server,
                    total: remote.total,
                    available: remote.available,
                    by_os: remote.by_os,
                    error: None,
                });
            }
            Err(error) => {
                tracing::warn!(server = %server, error = %error, "could not read a connected server's executor summary");
                summary.servers.push(FleetServerExecutorSummary {
                    server,
                    total: 0,
                    available: 0,
                    by_os: HashMap::new(),
                    error: Some(error),
                });
            }
        }
    }
    summary.servers.sort_by(|a, b| a.server.cmp(&b.server));
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_assignment::MockHostRegistry;
    use ah_domain_types::executor_features::FeatureHealth;
    use ah_rest_api_contract::{FleetConfig, FleetShape, OsRequirement};

    // =========================================================================
    // Unit Tests: Availability Aggregation
    // =========================================================================

    /// Verifies that hosts are correctly aggregated by OS.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_fleet_check_empty_dynamic_registry() {
        use crate::fleet_assignment::DynamicHostRegistry;

        let registry = DynamicHostRegistry::new();

        let config = FleetConfig::multi_os(FleetShape::new().with_linux(OsRequirement::exact(1)));

        let result = assign_fleet(&config, &registry);
        assert!(result.is_err());
    }

    /// Verifies that unregistering a host from DynamicHostRegistry affects availability.
    #[test]
    #[serial_test::parallel(env)]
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
            servers: Vec::new(),
        }
    }

    /// Verifies summary returns correct per-OS counts with mixed availability.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_executor_summary_empty_registry() {
        use crate::fleet_assignment::DynamicHostRegistry;

        let registry = DynamicHostRegistry::new();
        let summary = build_summary(&registry);

        assert_eq!(summary.total, 0);
        assert_eq!(summary.available, 0);
        assert!(summary.by_os.is_empty());
    }

    // =========================================================================
    // Unit Tests: Capability projection and entitlement (agentic-UX M9)
    // =========================================================================

    fn feature(name: &str, health: FeatureHealth) -> FeatureDescriptor {
        FeatureDescriptor {
            name: ah_domain_types::executor_features::FeatureName::new(name).expect("valid name"),
            version: "1.0.0".to_string(),
            attributes: std::collections::BTreeMap::new(),
            scope: ah_domain_types::executor_features::FeatureScope::SystemWide,
            health,
        }
    }

    fn sample_executor(capabilities: ExecutorCapabilities) -> Executor {
        Executor {
            id: "exec-1".to_string(),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            snapshot_capabilities: vec![],
            health: "healthy".to_string(),
            overlay: None,
            org_id: None,
            source: None,
            capabilities,
            session_root: Default::default(),
        }
    }

    /// @tag ah-rest-server
    /// @tag fleet-connect
    ///
    /// The executors handler projects OS, architecture, snapshot providers,
    /// sandbox profiles and entitlement as enumerable fields, and an unknown
    /// capability is **absent** rather than rendered as the prose `"unknown"`.
    /// Fails if capabilities come back as text an agent must parse, which makes
    /// automated target selection guesswork.
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_executor_capability_projection_is_machine_matchable() {
        // An executor that advertises everything: each field is a value or a
        // list of values, and the wire form carries no sentence.
        let advertised = vec![
            feature("snapshot.zfs", FeatureHealth::Available),
            feature("snapshot.git", FeatureHealth::Available),
            feature("container.docker", FeatureHealth::Available),
            feature("vm.kvm", FeatureHealth::Available),
        ];
        let full =
            project_executor_capabilities(Some("Linux"), Some("x86_64"), &advertised, Ok(()));
        assert_eq!(
            full.os.as_deref(),
            Some("linux"),
            "OS is normalized, not echoed"
        );
        assert_eq!(full.arch.as_deref(), Some("x86_64"));
        assert_eq!(
            full.snapshot_providers,
            vec!["git".to_string(), "zfs".to_string()],
            "providers are reported by the bare name --fs-snapshots takes"
        );
        assert_eq!(
            full.sandbox_profiles,
            vec![
                "devcontainer".to_string(),
                "disabled".to_string(),
                "local".to_string(),
                "vm".to_string(),
            ],
            "every reachable sandbox profile is enumerated"
        );
        assert!(full.entitled);
        assert_eq!(full.entitlement_reason, None);

        // The serialized form is what an agent actually matches against, so
        // assert the WIRE shape and not only the struct: every value is a
        // string token or an array of them, and `entitled` is a boolean.
        let wire = serde_json::to_value(&full).expect("capabilities serialize");
        assert_eq!(wire["os"], serde_json::json!("linux"));
        assert_eq!(wire["arch"], serde_json::json!("x86_64"));
        assert_eq!(wire["snapshotProviders"], serde_json::json!(["git", "zfs"]));
        assert_eq!(wire["entitled"], serde_json::json!(true));

        // The hosted gateway row: no durable platform labels. The projection
        // OMITS both fields rather than writing the `"unknown"` the display
        // strings carry — this is the whole defect the entry names, so it is
        // asserted on the wire form, where a matcher reads it.
        let unknown = project_executor_capabilities(Some("unknown"), Some("unknown"), &[], Ok(()));
        assert_eq!(unknown.os, None);
        assert_eq!(unknown.arch, None);
        let wire = serde_json::to_value(&unknown).expect("capabilities serialize");
        assert!(
            wire.get("os").is_none() && wire.get("arch").is_none(),
            "an unknown capability must be ABSENT, not rendered: {wire}"
        );
        assert!(
            !wire.to_string().contains("unknown"),
            "no field may carry the prose sentinel: {wire}"
        );
        assert_eq!(
            unknown.sandbox_profiles,
            vec!["disabled".to_string()],
            "`local` is a per-OS implementation and must not be claimed for an unknown OS"
        );
        // The premise behind that last assertion: `local` IS claimed when the
        // OS is known, so its absence above is about the unknown OS and not
        // about an empty feature list.
        assert!(
            project_executor_capabilities(Some("linux"), None, &[], Ok(()))
                .sandbox_profiles
                .contains(&"local".to_string()),
            "a known Linux executor must offer the local sandbox"
        );
        // An empty and a blank label are the same unknown.
        for sentinel in ["", "  ", "UNKNOWN"] {
            assert_eq!(
                project_executor_capabilities(Some(sentinel), None, &[], Ok(())).os,
                None,
                "{sentinel:?} must not be reported as an operating system"
            );
        }

        // An unavailable provider is not advertised; a degraded one is.
        let unhealthy = vec![
            feature(
                "snapshot.zfs",
                FeatureHealth::Unavailable {
                    reason: "systemd denies this service system mounts".to_string(),
                },
            ),
            feature(
                "snapshot.btrfs",
                FeatureHealth::Degraded {
                    reason: "nearly full".to_string(),
                },
            ),
        ];
        let projected = project_executor_capabilities(Some("linux"), None, &unhealthy, Ok(()));
        assert_eq!(
            projected.snapshot_providers,
            vec!["btrfs".to_string()],
            "an unavailable provider must not be offered, a degraded one must"
        );

        // Entitlement rides the same projection, as a boolean plus a closed
        // token — never a message.
        let denied = project_executor_capabilities(
            Some("linux"),
            None,
            &[],
            Err(ExecutorEntitlementDenial::OwnedByAnotherPrincipal),
        );
        assert!(!denied.entitled);
        assert_eq!(
            denied.entitlement_reason,
            Some(ExecutorEntitlementDenial::OwnedByAnotherPrincipal)
        );
        let wire = serde_json::to_value(&denied).expect("capabilities serialize");
        assert_eq!(
            wire["entitlementReason"],
            serde_json::json!("owned-by-another-principal"),
            "the denial is a stable kebab-case token a caller can branch on"
        );
    }

    /// @tag ah-rest-server
    /// @tag fleet-connect
    ///
    /// A caller with no executors and a caller not entitled to see them get
    /// distinguishable responses from the handler. Fails if both render as an
    /// empty list at the source, in which case no CLI wording can tell them
    /// apart.
    #[test]
    #[serial_test::parallel(env)]
    fn test_an_empty_fleet_and_an_unentitled_caller_are_different_responses() {
        // An entitled caller with an empty fleet.
        let entitled = fleet_entitlement(DeploymentMode::MultiTenant, Some("viewer"));
        assert_eq!(entitled, FleetEntitlement::Entitled);
        let empty = executor_inventory(entitled, Vec::new(), 1, 50);

        // A caller whose credential resolved no organization membership.
        let anonymous = fleet_entitlement(DeploymentMode::MultiTenant, None);
        let forbidden = executor_inventory(anonymous, Vec::new(), 1, 50);

        // Both list zero executors — that is the premise, and it is why the
        // distinction has to live somewhere other than `items`.
        assert!(empty.items.is_empty() && forbidden.items.is_empty());

        // And the two responses are different, on the wire, in a field a
        // machine reads.
        let empty_wire = serde_json::to_value(&empty).expect("inventory serializes");
        let forbidden_wire = serde_json::to_value(&forbidden).expect("inventory serializes");
        assert_ne!(
            empty_wire, forbidden_wire,
            "an empty fleet and a forbidden one must not be the same bytes"
        );
        assert_eq!(
            empty_wire["entitlement"]["status"],
            serde_json::json!("entitled")
        );
        assert_eq!(
            forbidden_wire["entitlement"]["status"],
            serde_json::json!("not-entitled")
        );
        assert_eq!(
            forbidden_wire["entitlement"]["missingEntitlement"],
            serde_json::json!("org.view"),
            "the refusal must name the verb to ask for"
        );
        assert!(
            forbidden_wire["entitlement"].get("role").is_none(),
            "a credential with no membership must not be reported as holding a role: {forbidden_wire}"
        );

        // A role that exists and does not grant the view verb is a THIRD
        // answer, and reports the role so the reader knows which one to change.
        let wrong_role = fleet_entitlement(DeploymentMode::MultiTenant, Some("no_such_role"));
        let wire = serde_json::to_value(executor_inventory(wrong_role, Vec::new(), 1, 50))
            .expect("inventory serializes");
        assert_eq!(
            wire["entitlement"]["status"],
            serde_json::json!("not-entitled")
        );
        assert_eq!(
            wire["entitlement"]["role"],
            serde_json::json!("no_such_role")
        );

        // A single-user deployment is entitled with no role at all: there is
        // one user and the fleet is theirs. Without this the local CLI would
        // be told it may not see its own machine.
        assert_eq!(
            fleet_entitlement(DeploymentMode::SingleUser, None),
            FleetEntitlement::Entitled
        );

        // An unentitled response reports no `total` either, because a count is
        // exactly what the refusal withholds.
        let hidden = executor_inventory(
            fleet_entitlement(DeploymentMode::MultiTenant, None),
            vec![sample_executor(project_executor_capabilities(
                Some("linux"),
                None,
                &[],
                Ok(()),
            ))],
            1,
            50,
        );
        assert_eq!(hidden.total, 0, "a refusal must not leak the fleet's size");
        assert!(hidden.items.is_empty());

        // An entitled response with executors does report them, so the two
        // assertions above are about the refusal and not about the assembler
        // dropping everything.
        let visible = executor_inventory(
            FleetEntitlement::Entitled,
            vec![sample_executor(project_executor_capabilities(
                Some("linux"),
                None,
                &[],
                Ok(()),
            ))],
            1,
            50,
        );
        assert_eq!(visible.total, 1);
        assert_eq!(visible.items.len(), 1);

        // Per-executor entitlement is the second half of the distinction: an
        // executor can be visible and unusable, and each refusal is named.
        let caller = FleetCaller {
            mode: DeploymentMode::MultiTenant,
            org_id: "org-mine",
            user_id: Some("user-me"),
        };
        assert_eq!(
            executor_use_entitlement(
                &FleetEntitlement::Entitled,
                caller,
                ExecutorBinding::default()
            ),
            Ok(())
        );
        assert_eq!(
            executor_use_entitlement(
                &FleetEntitlement::Entitled,
                caller,
                ExecutorBinding {
                    org_id: Some("org-theirs"),
                    owner_user_id: None,
                }
            ),
            Err(ExecutorEntitlementDenial::OtherOrganization)
        );
        assert_eq!(
            executor_use_entitlement(
                &FleetEntitlement::Entitled,
                caller,
                ExecutorBinding {
                    org_id: Some("org-mine"),
                    owner_user_id: Some("user-someone-else"),
                }
            ),
            Err(ExecutorEntitlementDenial::OwnedByAnotherPrincipal)
        );
        assert_eq!(
            executor_use_entitlement(
                &FleetEntitlement::Entitled,
                caller,
                ExecutorBinding {
                    org_id: Some("org-mine"),
                    owner_user_id: Some("user-me"),
                }
            ),
            Ok(()),
            "an owner may use the machine they enrolled"
        );
        assert_eq!(
            executor_use_entitlement(
                &fleet_entitlement(DeploymentMode::MultiTenant, None),
                caller,
                ExecutorBinding::default()
            ),
            Err(ExecutorEntitlementDenial::NoFleetEntitlement)
        );
        // Single-user mode does not apply the cross-organization refusal: the
        // one org is the caller's, and the in-memory registry rows carry no
        // org at all.
        assert_eq!(
            executor_use_entitlement(
                &FleetEntitlement::Entitled,
                FleetCaller {
                    mode: DeploymentMode::SingleUser,
                    org_id: "org-mine",
                    user_id: None,
                },
                ExecutorBinding {
                    org_id: Some("org-whatever"),
                    owner_user_id: None,
                }
            ),
            Ok(())
        );
    }

    /// @tag ah-rest-server
    /// @tag fleet-connect
    ///
    /// On a single-user deployment the owner resolves no user id (the owner
    /// key and every named key authenticate as the deployment owner), while
    /// the self-enroll mint anchors the machines it enrolls to
    /// `SINGLE_USER_PRINCIPAL_ID`. The verdict must compare the two as the
    /// same principal, as placement does (`owner_principal`), or the owner
    /// is told their own machine is somebody else's
    /// (`issues/2026-11-17-a-single-user-hub-lists-the-owners-own-self-enrolled-executor-as-owned-by-another-principal.org`).
    /// A multi-tenant caller with no user id still owns nothing.
    #[test]
    fn test_the_single_user_owner_may_use_the_machines_it_self_enrolled() {
        use crate::handlers::executor_enrollment::SINGLE_USER_PRINCIPAL_ID;
        let owned_by = |owner| ExecutorBinding {
            org_id: Some("org-mine"),
            owner_user_id: Some(owner),
        };
        let caller = |mode, user_id| FleetCaller {
            mode,
            org_id: "org-mine",
            user_id,
        };
        assert_eq!(
            executor_use_entitlement(
                &FleetEntitlement::Entitled,
                caller(DeploymentMode::SingleUser, None),
                owned_by(SINGLE_USER_PRINCIPAL_ID),
            ),
            Ok(()),
            "the single user's own self-enrolled machine is usable by the owner key"
        );
        assert_eq!(
            executor_use_entitlement(
                &FleetEntitlement::Entitled,
                caller(DeploymentMode::SingleUser, Some("  ")),
                owned_by(SINGLE_USER_PRINCIPAL_ID),
            ),
            Ok(()),
            "a blank user id is no principal, exactly as the mint treats it"
        );
        // The rule is still live on a single-user hub: a machine bound to an
        // explicit other id is not the owner's.
        assert_eq!(
            executor_use_entitlement(
                &FleetEntitlement::Entitled,
                caller(DeploymentMode::SingleUser, None),
                owned_by("user-someone-else"),
            ),
            Err(ExecutorEntitlementDenial::OwnedByAnotherPrincipal)
        );
        // Fail-closed where the absence of a user id IS ambiguity.
        assert_eq!(
            executor_use_entitlement(
                &FleetEntitlement::Entitled,
                caller(DeploymentMode::MultiTenant, None),
                owned_by(SINGLE_USER_PRINCIPAL_ID),
            ),
            Err(ExecutorEntitlementDenial::OwnedByAnotherPrincipal)
        );
    }

    /// @tag ah-rest-server
    /// @tag fleet-connect
    ///
    /// The **list handler** applies the entitlement of the *request's own*
    /// principal, and applies it in exactly one place. Fails if entitlement is
    /// a constant, or is computed for a role the request did not carry -- the
    /// shape M9's mutation pass found, where four separate sites could each be
    /// replaced by a constant "yes" with every other cell still green.
    ///
    /// Multi-tenant mode with BYO executors **off** is the configuration this
    /// needs and the reason it is a cell rather than a request: single-user
    /// mode short-circuits `fleet_entitlement` to `Entitled`, so in the only
    /// deployment a portable fixture can serve over HTTP the role argument is
    /// ignored and the mutation is observationally identical. Switching the
    /// deployment mode in-process is what makes the reader observable at all.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_the_list_handler_applies_the_requests_own_entitlement() {
        use crate::fleet_assignment::DynamicHostRegistry;
        use crate::handlers::capabilities::list_executors_legacy;
        use crate::middleware::tenant::AuthenticatedTenantPrincipal;
        use ah_rest_api_contract::PaginationQuery;

        let org = ah_local_db::TenantId::default().to_string();
        let mut config = crate::config::ServerConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            ..Default::default()
        };
        // BYO off: the gateway read is the half that needs a hosted
        // PostgreSQL catalog, and what is under test here is the verdict.
        config.platform.byo_executor_enabled = false;
        let deps = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies");
        let mut state = deps.into_state();
        let registry = DynamicHostRegistry::new();
        registry.register(
            AvailableHost::new("linux-01", OperatingSystem::Linux).with_tenant_id(org.clone()),
        );
        state.host_registry = std::sync::Arc::new(registry);

        let tenant = TenantContext::new(ah_local_db::TenantId::new(&org).expect("tenant id"));
        let team_ctx = TeamContext::new(tenant, None);
        let list = |role: Option<&'static str>| {
            let state = state.clone();
            let team_ctx = team_ctx.clone();
            async move {
                let principal = AuthenticatedTenantPrincipal {
                    user_id: Some("user-me".to_string()),
                    role: role.map(str::to_string),
                };
                let Json(inventory) = list_executors_legacy(
                    team_ctx,
                    principal,
                    state,
                    PaginationQuery {
                        page: None,
                        per_page: None,
                    },
                )
                .await
                .expect("the list handler answers");
                inventory
            }
        };

        // The premise: a member role sees the fleet. Without this the refusal
        // below would be true of a handler that refuses everybody.
        let seen = list(Some("viewer")).await;
        assert_eq!(seen.entitlement, FleetEntitlement::Entitled);
        assert_eq!(seen.total, 1, "a member must see the registry host");
        assert_eq!(seen.items.len(), 1);
        assert!(
            seen.items[0].capabilities.entitled,
            "a member must be told it may use the executor it can see"
        );

        // The conclusion: a credential that resolved no organization
        // membership is refused, by name, and is told nothing about the size
        // of the fleet.
        let hidden = list(None).await;
        assert_eq!(
            hidden.entitlement,
            FleetEntitlement::NotEntitled {
                missing_entitlement: FLEET_VIEW_ENTITLEMENT.to_string(),
                role: None,
            },
            "a role-less request must be refused, naming the verb it lacks"
        );
        assert!(hidden.items.is_empty(), "a refusal lists nothing");
        assert_eq!(hidden.total, 0, "a refusal must not leak the fleet's size");
        // Disclosure, asserted on the serialized response rather than inferred
        // from the two assertions above. This is what makes the cost guard in
        // the handler *a cost guard*: with it removed the registry is read and
        // every row is mapped, and the caller must still receive none of it.
        // The mutation campaign measured both halves — removing the guard
        // changes nothing a caller sees, while removing `executor_inventory`'s
        // own verdict check fails this assertion.
        let wire = serde_json::to_string(&hidden).expect("inventory serializes");
        assert!(
            !wire.contains("linux-01"),
            "an unentitled caller must receive no executor id at all: {wire}"
        );

        // And a role that exists without granting the verb is the third
        // answer, carrying the role so the reader knows which one to change.
        let wrong_role = list(Some("no_such_role")).await;
        assert_eq!(
            wrong_role.entitlement,
            FleetEntitlement::NotEntitled {
                missing_entitlement: FLEET_VIEW_ENTITLEMENT.to_string(),
                role: Some("no_such_role".to_string()),
            }
        );
        assert_eq!(wrong_role.total, 0);
    }

    /// Verifies pagination on executor list (unit-level logic test).
    #[test]
    #[serial_test::parallel(env)]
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
