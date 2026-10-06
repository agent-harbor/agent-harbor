// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability discovery endpoints

use std::collections::HashSet;

use crate::config::DeploymentMode;
use crate::fleet_assignment::HostRegistry;
use crate::state::AppState;
use crate::{ServerError, ServerResult};
use ah_local_db::{DEFAULT_CELL_ID, ExecutorGatewayStore, TeamContext, TenantContext};
use ah_rest_api_contract::{
    AgentCapability, Executor, PaginationQuery, RuntimeCapability, RuntimeType,
};
use axum::Json;
use axum::extract::{Extension, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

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
            agent_type: "codex".to_string(),
            versions: vec!["latest".to_string()],
        },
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

/// Query parameters carried by the M8.g
/// `GET /api/v1/executors?features=<name>&healthy=true` view of this
/// endpoint.
///
/// Parsed loosely (every field optional) so the legacy pagination view
/// is unaffected.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ExecutorsListQuery {
    /// Comma-separated feature names. When non-empty, dispatch to
    /// the M8.g feature-filtered handler in
    /// `handlers::executor_features::list_executors_by_features` and
    /// return the inventory shape `{ "executors": [...] }` instead
    /// of the legacy `ExecutorsListResponse` shape.
    #[serde(default)]
    pub features: Option<String>,
    /// M8.g: only Available rows when set.
    #[serde(default)]
    pub healthy: Option<bool>,
    /// Legacy pagination — only honoured on the legacy code path.
    #[serde(default)]
    pub page: Option<u32>,
    /// Legacy pagination — only honoured on the legacy code path.
    #[serde(default, rename = "perPage")]
    pub per_page: Option<u32>,
}

/// List available executors.
///
/// Returns executors from the dynamic host registry by default. When
/// the M8.g `features=` query parameter is supplied, dispatches to
/// the capability inventory handler and returns the M8.g shape
/// `{ "executors": [ids] }` instead.
///
/// In multi-tenant mode, the legacy view filters by the calling
/// tenant via the host registry and the signed-org BYO gateway authority.
/// The M8.g inventory view reads the org-keyed `executor_features` on the
/// request pool (see the `handlers::executor_features` module docs: on
/// hosted PostgreSQL it fails closed to an empty inventory).
pub async fn list_executors(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
    Query(query): Query<ExecutorsListQuery>,
) -> axum::response::Response {
    // M8.g dispatch: when the caller passes the `features=` query
    // parameter at all (even empty), they are asking the
    // capability-inventory question and expect the M8.g response
    // shape (`{ "executors": [ids] }`). With no `features=` we fall
    // through to the legacy host-registry view that returns
    // `{ items: Executor[] }` with pagination metadata.
    //
    // The "empty features" case is meaningful: callers use it to
    // ask "which executors have anything advertised at all?", and
    // the M8.g handler's `list_known_executors` path answers that.
    let dispatch_to_features = query.features.is_some();

    if dispatch_to_features {
        return crate::handlers::executor_features::list_executors_by_features(
            Extension(tenant_ctx),
            State(state),
            Query(crate::handlers::executor_features::ListExecutorsQuery {
                features: query.features,
                healthy: query.healthy,
            }),
        )
        .await
        .into_response();
    }

    let pagination = PaginationQuery {
        page: query.page,
        per_page: query.per_page,
    };
    match list_executors_legacy(team_ctx, state, pagination).await {
        Ok(json) => json.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn list_executors_legacy(
    team_ctx: TeamContext,
    state: AppState,
    pagination: PaginationQuery,
) -> ServerResult<Json<ExecutorsListResponse>> {
    let org_id = team_ctx.org_id().as_str();
    let team_id = team_ctx.team().map(|team| team.as_str());
    let hosts = state.host_registry.get_available_hosts();
    let mut all_executors: Vec<Executor> = hosts
        .into_iter()
        .filter(|host| {
            state.config.deployment_mode == DeploymentMode::SingleUser
                || host.org_id.as_deref() == Some(org_id)
        })
        .map(|h| Executor {
            id: h.name.clone(),
            os: format!("{:?}", h.os).to_lowercase(),
            arch: "x86_64".to_string(),
            snapshot_capabilities: vec![],
            health: "healthy".to_string(),
            overlay: None,
            org_id: h.org_id.clone(),
            // The in-memory host registry predates enrollment provenance and
            // holds no evidence either way; saying nothing is the honest
            // answer, and Fleet Connect M2 does not invent one.
            source: None,
        })
        .collect();

    // Hosted BYO gateways and the public REST server are separate processes,
    // so the REST process's in-memory host/presence registries cannot describe
    // live operator executors. Use the same durable org/team-scoped authority as
    // task placement: a current gateway lease bound to an active issued SVID.
    // This makes the WebUI inventory agree with the scheduler without trusting
    // cleartext executor claims or leaking another org/team's executor ids.
    //
    // Fleet Connect M2 widened this from multi-tenant-only to "wherever BYO
    // executors are enabled". The gate was never about tenancy — the query
    // below is org-scoped in every mode, and in a single-user deployment the
    // one org is the caller's — it was about which deployments had hosted
    // gateways at all. A single-user `ah server start` with the fleet listener
    // up has exactly the same split-process problem, and before this the
    // machine a user had just enrolled by signing in was invisible in the very
    // endpoint that answers "what is in my fleet?".
    //
    // Every read below runs in the caller's signed org transaction: the team
    // predicate reads `executor_team_authorizations` (forced-RLS on hosted
    // PostgreSQL, so an executor authorized into the active team is invisible
    // on the bare request pool), and the provenance lookup reads the SVID
    // qualified by the same org. The transaction only reads.
    if state.config.platform.byo_executor_enabled {
        let inventory_unavailable = |err: String| {
            tracing::error!(
                org_id,
                team_id = team_id.unwrap_or("<org-level>"),
                error = %err,
                "hosted BYO executor inventory authority is unavailable"
            );
            ServerError::Internal(
                "Hosted BYO executor inventory is temporarily unavailable".to_string(),
            )
        };
        let mut tx = state
            .db
            .begin_tenant_tx(org_id)
            .await
            .map_err(|err| inventory_unavailable(err.to_string()))?;
        let gateways = ExecutorGatewayStore::list_active_for_team_on(
            &mut tx,
            DEFAULT_CELL_ID,
            org_id,
            team_id,
            chrono::Utc::now().timestamp(),
        )
        .await
        .map_err(|err| inventory_unavailable(err.to_string()))?;
        let mut known_ids: HashSet<String> =
            all_executors.iter().map(|executor| executor.id.clone()).collect();
        for gateway in gateways {
            if !known_ids.insert(gateway.executor_id.clone()) {
                continue;
            }
            // Fleet Connect M2 §2.4.4: provenance comes off the issued SVID,
            // not off anything the executor claims. `owner_user_id` is written
            // at redemption from the signed bootstrap token's scope, and only
            // the self-enroll mint puts an owner on a token — so a bound owner
            // *is* the record that a user's own daemon enrolled this device.
            //
            // Fleet Connect M3 routes the derivation through
            // `EnrollmentProvenance`, which the presence registry also uses, so
            // the provenance a user READS here and the provenance an operator
            // alert hangs off (§6.7.1) cannot develop two answers.
            let source = match gateway.svid_serial.as_deref() {
                Some(serial) => match ah_local_db::IssuedSvidStore::get_by_serial_for_tenant_on(
                    &mut tx, org_id, serial,
                )
                .await
                {
                    Ok(Some(row)) => {
                        crate::executor_presence::EnrollmentProvenance::from_owner_user_id(
                            row.owner_user_id.as_deref(),
                        )
                        .as_wire_str()
                        .map(str::to_string)
                    }
                    // No row, or an unreadable one: report nothing rather than
                    // guessing. A wrong provenance is worse than none, because
                    // §2.4.4 hangs an alerting decision off it.
                    Ok(None) => None,
                    Err(err) => {
                        tracing::warn!(
                            executor_id = %gateway.executor_id,
                            error = %err,
                            "could not read the issued SVID backing this gateway; \
                             reporting its enrollment provenance as unknown"
                        );
                        None
                    }
                },
                None => None,
            };
            all_executors.push(Executor {
                id: gateway.executor_id,
                // Gateway ownership does not yet durably persist the
                // Hello platform labels. Keep those display-only fields
                // honest instead of guessing from the REST server host.
                os: "unknown".to_string(),
                arch: "unknown".to_string(),
                snapshot_capabilities: vec![],
                health: "healthy".to_string(),
                overlay: None,
                // The presence resolver returned only rows bound to an SVID
                // of this signed organization.
                org_id: Some(org_id.to_string()),
                source,
            });
        }
        tx.commit().await.map_err(|err| inventory_unavailable(err.to_string()))?;
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn agent_catalog_includes_codex_for_webui_byo_tasks() {
        let Json(response) = list_agents().await.expect("list agent capabilities");
        assert!(
            response.items.iter().any(|agent| {
                agent.agent_type == "codex" && agent.versions.iter().any(|v| v == "latest")
            }),
            "the WebUI catalog must expose Codex latest for an enrolled BYO executor"
        );
    }
}
