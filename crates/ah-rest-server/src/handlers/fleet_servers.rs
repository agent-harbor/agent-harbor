// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/fleet/servers` and `GET /api/v1/fleet/servers/{name}/executors`
//! (Self-Hosted-Fleet M14): the daemon's connected servers and each one's
//! executors, for the local WebUI's new-task form. Served through the
//! [`crate::fleet_upstream::FleetUpstream`] the daemon runtime installs; see
//! that module for a server with none.

use ah_rest_api_contract::{ExecutorInventory, FleetServersResponse};
use axum::Json;
use axum::extract::{Path, State};

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// Every connected server of this daemon, by name; empty on a server
/// connected to no other.
#[utoipa::path(
    get,
    path = "/api/v1/fleet/servers",
    responses(
        (status = 200, description = "The connected servers", body = FleetServersResponse),
    )
)]
pub async fn list_fleet_servers(State(state): State<AppState>) -> Json<FleetServersResponse> {
    let mut servers = state
        .config
        .fleet_upstream
        .get()
        .map(|upstream| upstream.servers())
        .unwrap_or_default();
    servers.sort_by(|a, b| a.name.cmp(&b.name));
    Json(FleetServersResponse { servers })
}

/// The executors of the connected server `name`: its `GET /api/v1/executors`
/// (the inventory, with each executor's advertised capabilities), read over
/// this daemon's connection with the catalog entry's credential.
#[utoipa::path(
    get,
    path = "/api/v1/fleet/servers/{name}/executors",
    params(("name" = String, Path, description = "The `[servers.<name>]` catalog name")),
    responses(
        (status = 200, description = "The server's executor inventory"),
        (status = 404, description = "No connected server of that name"),
        (status = 503, description = "The server is not reachable now"),
    )
)]
pub async fn list_fleet_server_executors(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> ServerResult<Json<ExecutorInventory>> {
    let Some(upstream) = state.config.fleet_upstream.get() else {
        return Err(ServerError::NotFound(format!(
            "no connected server named '{name}': this server is connected to no other"
        )));
    };
    Ok(Json(upstream.executors(name.trim()).await?))
}
