// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extras management REST endpoints (`/api/v1/extras`) — the list/info/add/
//! remove/install/publish surface used by the CLI, GUI, and (later) the
//! Marketplace. See `specs/Public/Extras.md` §"REST surface".
//!
//! The handlers delegate to the SHARED service ([`ah_extras::manage`]) that the
//! `ah extras` CLI uses, so the REST surface and the CLI never diverge:
//! `add --from` / `install --from` reduce to the add-from-file primitive
//! ([`ah_extras::load_extra`]), edits land in the `[extras] default` set at the
//! chosen config scope, and the EX3 monotonic policy floor composes the
//! effective set. The Marketplace fetch (`install` without `from`) and `publish`
//! are honestly deferred to EX6.

use axum::Json;
use axum::extract::{Path, Query};
use serde::Deserialize;

use crate::error::{ServerError, ServerResult};
use ah_extras::manage::{self, ExtrasScope};
use ah_rest_api_contract::{
    AddExtraRequest, ExtraCredentialInfo, ExtraInfo, ExtraMcpServerInfo, ExtrasListResponse,
    ExtrasMutationResponse,
};
use config_core::paths::Paths;
use config_core::provenance::Provenance;

/// Resolve the host's config file paths (the layers `ah` itself merges).
fn host_paths() -> Paths {
    config_core::paths::discover_paths(None)
}

/// Resolve the host's config provenance (the per-scope `[extras] default`
/// history the floor composes).
fn host_provenance(paths: &Paths) -> ServerResult<Provenance> {
    Ok(config_core::load_all(paths, None)
        .map_err(|err| ServerError::Internal(format!("failed to load configuration: {err}")))?
        .provenance)
}

/// Map a scope token from the request into the typed [`ExtrasScope`].
fn parse_scope(scope: Option<&str>) -> ServerResult<ExtrasScope> {
    match scope {
        None => Ok(ExtrasScope::User),
        Some(token) => {
            ExtrasScope::parse(token).map_err(|err| ServerError::BadRequest(err.to_string()))
        }
    }
}

/// Convert the service's manifest summary into the REST contract type.
fn to_contract_info(info: manage::ExtraInfoData) -> ExtraInfo {
    ExtraInfo {
        name: info.name,
        version: info.version,
        description: info.description,
        privileged: info.privileged,
        content_address: info.content_address,
        skills: info.skills,
        mcp_servers: info
            .mcp_servers
            .into_iter()
            .map(|(name, transport)| ExtraMcpServerInfo { name, transport })
            .collect(),
        credentials: info
            .credentials
            .into_iter()
            .map(|(name, kind)| ExtraCredentialInfo { name, kind })
            .collect(),
        plugins: info.plugins,
    }
}

/// List Extras: the effective default set (after the policy floor) and the
/// Extra names installed in the local store.
#[utoipa::path(
    get,
    path = "/api/v1/extras",
    responses(
        (status = 200, description = "The effective default set + installed store", body = ExtrasListResponse),
        (status = 500, description = "Internal server error")
    ),
    tag = "extras"
)]
pub async fn list_extras() -> ServerResult<Json<ExtrasListResponse>> {
    let paths = host_paths();
    let provenance = host_provenance(&paths)?;
    let set = manage::effective_default(&provenance);
    let installed = manage::installed_extras();
    Ok(Json(ExtrasListResponse {
        default: set.effective,
        installed,
        clamped: set.clamped,
    }))
}

/// Show an installed Extra's parsed manifest.
#[utoipa::path(
    get,
    path = "/api/v1/extras/{name}",
    params(("name" = String, Path, description = "The Extra name as stored in the local store")),
    responses(
        (status = 200, description = "The Extra manifest summary", body = ExtraInfo),
        (status = 404, description = "Extra not installed")
    ),
    tag = "extras"
)]
pub async fn get_extra(Path(name): Path<String>) -> ServerResult<Json<ExtraInfo>> {
    let info = manage::extra_info(&name).map_err(|err| ServerError::NotFound(err.to_string()))?;
    Ok(Json(to_contract_info(info)))
}

/// Add an Extra to the `[extras] default` set at the chosen scope. `from`
/// add-from-files a local source into the store first (the primitive the
/// Marketplace install reduces to).
#[utoipa::path(
    post,
    path = "/api/v1/extras",
    request_body = AddExtraRequest,
    responses(
        (status = 200, description = "The Extra was added to the default set", body = ExtrasMutationResponse),
        (status = 400, description = "Invalid request or add-from-file failure")
    ),
    tag = "extras"
)]
pub async fn add_extra(
    Json(req): Json<AddExtraRequest>,
) -> ServerResult<Json<ExtrasMutationResponse>> {
    let paths = host_paths();
    let scope = parse_scope(req.scope.as_deref())?;
    let from = req.from.as_ref().map(std::path::PathBuf::from);
    let outcome = manage::add_extra(&paths, &req.name, from.as_deref(), scope)
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    Ok(Json(ExtrasMutationResponse {
        scope: scope.as_str().to_string(),
        reference: req.name,
        default: outcome.default,
        floor_warning: outcome.floor_warning,
    }))
}

/// Query parameters for `DELETE /api/v1/extras/{name}`.
#[derive(Debug, Default, Deserialize)]
pub struct RemoveExtraQuery {
    /// The config scope to edit (`user` | `repo` | `repo-user`); default `user`.
    pub scope: Option<String>,
    /// Also delete the Extra's files from the local store.
    #[serde(default)]
    pub purge: bool,
}

/// Remove an Extra from the `[extras] default` set at the chosen scope.
#[utoipa::path(
    delete,
    path = "/api/v1/extras/{name}",
    params(
        ("name" = String, Path, description = "The Extra name to remove"),
        ("scope" = Option<String>, Query, description = "Config scope: user (default), repo, repo-user"),
        ("purge" = Option<bool>, Query, description = "Also delete the Extra's files from the store")
    ),
    responses(
        (status = 200, description = "The Extra was removed from the default set", body = ExtrasMutationResponse),
        (status = 400, description = "Invalid request")
    ),
    tag = "extras"
)]
pub async fn remove_extra(
    Path(name): Path<String>,
    Query(query): Query<RemoveExtraQuery>,
) -> ServerResult<Json<ExtrasMutationResponse>> {
    let paths = host_paths();
    let scope = parse_scope(query.scope.as_deref())?;
    let default = manage::remove_extra(&paths, &name, scope, query.purge)
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    Ok(Json(ExtrasMutationResponse {
        scope: scope.as_str().to_string(),
        reference: name,
        default,
        floor_warning: None,
    }))
}

/// Install an Extra (`name[@version]`). For EX5a the Marketplace fetch is
/// deferred to EX6, so a local `from` source is required; install then reduces
/// to the same add-from-file path as `add`.
#[utoipa::path(
    post,
    path = "/api/v1/extras/install",
    request_body = AddExtraRequest,
    responses(
        (status = 200, description = "The Extra was installed and added to the default set", body = ExtrasMutationResponse),
        (status = 400, description = "Invalid request; the Marketplace fetch is EX6 — provide `from`")
    ),
    tag = "extras"
)]
pub async fn install_extra(
    Json(req): Json<AddExtraRequest>,
) -> ServerResult<Json<ExtrasMutationResponse>> {
    let paths = host_paths();
    let scope = parse_scope(req.scope.as_deref())?;
    let from = req.from.as_ref().map(std::path::PathBuf::from);
    let outcome = manage::install_extra(&paths, &req.name, from.as_deref(), scope)
        .map_err(|err| ServerError::BadRequest(err.to_string()))?;
    Ok(Json(ExtrasMutationResponse {
        scope: scope.as_str().to_string(),
        reference: req.name,
        default: outcome.default,
        floor_warning: outcome.floor_warning,
    }))
}

/// Publish an Extra to the Marketplace — gated by `publication.approve` and
/// delivered in EX6. Returns an honest `503 Service Unavailable` rather than
/// faking a publish or its authorization.
#[utoipa::path(
    post,
    path = "/api/v1/extras/publish",
    responses(
        (status = 503, description = "Marketplace publish is delivered in EX6 (gated by publication.approve)")
    ),
    tag = "extras"
)]
pub async fn publish_extra() -> ServerResult<Json<ExtrasMutationResponse>> {
    Err(ServerError::ServiceUnavailable(
        "Marketplace publish (gated by the `publication.approve` grant) is not yet available; it is \
         delivered in EX6. See specs/Public/Extras.milestones.org."
            .to_string(),
    ))
}
