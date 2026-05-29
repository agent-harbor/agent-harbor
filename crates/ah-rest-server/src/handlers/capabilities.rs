// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability discovery endpoints

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::fleet_assignment::HostRegistry;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    AgentCapability, Executor, PaginationQuery, RuntimeCapability, RuntimeType,
};
use axum::Json;
use axum::extract::{Extension, Query, State};
use serde::Serialize;

/// Response wrapper for list endpoints to match client expectations.
/// The TypeScript client expects all list endpoints to return `{ items: [...] }` structure.
#[derive(Serialize)]
pub struct AgentsListResponse {
    pub items: Vec<AgentCapability>,
}

/// Response wrapper for runtimes list endpoint
#[derive(Serialize)]
pub struct RuntimesListResponse {
    pub items: Vec<RuntimeCapability>,
}

/// Response wrapper for executors list endpoint
#[derive(Serialize)]
pub struct ExecutorsListResponse {
    pub items: Vec<Executor>,
    /// Total number of executors (before pagination).
    pub total: usize,
    /// Current page (1-based).
    pub page: u32,
    /// Items per page.
    #[serde(rename = "perPage")]
    pub per_page: u32,
}

/// List available agents
pub async fn list_agents() -> ServerResult<Json<AgentsListResponse>> {
    let agents = vec![
        AgentCapability {
            agent_type: "claude-code".to_string(),
            versions: vec!["latest".to_string()],
        },
        AgentCapability {
            agent_type: "openhands".to_string(),
            versions: vec!["latest".to_string()],
        },
    ];

    Ok(Json(AgentsListResponse { items: agents }))
}

/// List available runtimes
pub async fn list_runtimes() -> ServerResult<Json<RuntimesListResponse>> {
    let runtimes = vec![
        RuntimeCapability {
            runtime_type: RuntimeType::Devcontainer,
            images: vec!["ghcr.io/devcontainers/base:ubuntu".to_string()],
            paths: vec![".devcontainer/devcontainer.json".to_string()],
            sandbox_profiles: vec!["default".to_string(), "disabled".to_string()],
        },
        RuntimeCapability {
            runtime_type: RuntimeType::Local,
            images: vec![],
            paths: vec![],
            sandbox_profiles: vec!["default".to_string(), "disabled".to_string()],
        },
    ];

    Ok(Json(RuntimesListResponse { items: runtimes }))
}

/// List available executors
///
/// Returns executors from the dynamic host registry. The registry is
/// pre-populated with standard multi-OS hosts and can be updated at runtime
/// (e.g., by QUIC executor enrollment or E2E test setup).
///
/// In multi-tenant mode, this endpoint returns executors scoped to the
/// requesting tenant. Each executor includes its bound tenant_id.
///
/// # Tenant Isolation
///
/// Executors are bound to tenants during enrollment. The `tenant_id` field
/// is used to:
/// 1. Filter which executors a tenant can see
/// 2. Validate task assignments match executor tenant binding
/// 3. Ensure fleet homogeneity (all fleet members same tenant)
pub async fn list_executors(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(pagination): Query<PaginationQuery>,
) -> ServerResult<Json<ExecutorsListResponse>> {
    let tenant_id = tenant_ctx.tenant_id().as_str();
    let hosts = state.host_registry.get_available_hosts();
    let all_executors: Vec<Executor> = hosts
        .into_iter()
        .filter(|host| {
            state.config.deployment_mode == DeploymentMode::SingleUser
                || host.tenant_id.as_deref() == Some(tenant_id)
        })
        .map(|h| Executor {
            id: h.name.clone(),
            os: format!("{:?}", h.os).to_lowercase(),
            arch: "x86_64".to_string(),
            snapshot_capabilities: vec![],
            health: "healthy".to_string(),
            overlay: None,
            tenant_id: h.tenant_id.clone(),
        })
        .collect();

    let total = all_executors.len();
    let page = pagination.page.unwrap_or(1).max(1);
    let per_page = pagination.per_page.unwrap_or(50).clamp(1, 200);

    let start = ((page - 1) as usize) * (per_page as usize);
    let items: Vec<Executor> =
        all_executors.into_iter().skip(start).take(per_page as usize).collect();

    Ok(Json(ExecutorsListResponse {
        items,
        total,
        page,
        per_page,
    }))
}
