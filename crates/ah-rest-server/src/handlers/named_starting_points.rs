// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read endpoints of named starting-point definitions
//! (`specs/Named-Starting-Points.md` § "Definition" → "Command line and
//! REST"; campaign milestone NSP1).
//!
//! | Route                                                         | Who may call             |
//! | ------------------------------------------------------------- | ------------------------ |
//! | `GET /api/v1/workspaces/{id}/starting-points`                 | membership of the team   |
//! | `GET /api/v1/workspaces/{id}/starting-points/{name}`          | membership of the team   |
//! | `GET /api/v1/workspaces/{id}/starting-points/{name}/resolution` | membership of the team |
//!
//! The workspace is found as every catalog read finds it: another team's
//! workspace is not found, never forbidden. The definitions are the
//! `[starting-points]` tables of the workspace's **DB workspace layer**: the
//! server has no checkout of the workspace file, so its definitions are read
//! where the checkout is (`ah_named_starting_points::catalog`).
//!
//! A resolution never fetches. It plans, through the definition's
//! materializer, from the resolution snapshot this server's preparer
//! recorded for the workspace's enrolled commit (as an execution profile
//! preview does); a commit nobody resolved yet is answered `409` naming it.

use std::collections::BTreeSet;

use ah_local_db::{TeamContext, TeamPermission, WorkspaceCatalog};
use ah_named_starting_points::catalog::{CatalogEntry, DefinitionCatalog};
use ah_named_starting_points::resolve_definition;
use ah_project_materializer::registry::ProjectMaterializerRegistry;
use ah_project_materializer::snapshots::SnapshotStore;
use ah_project_materializer::{
    PreparerOptions, ProjectMaterializerClient, ProjectMaterializerPreparer,
};
use ah_rest_api_contract::{
    NamedStartingPoint, NamedStartingPointList, NamedStartingPointRefusal,
    NamedStartingPointResolution,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
};

use crate::ServerResult;
use crate::config::{DbLayerSelectors, resolve_database_configuration};
use crate::error::ServerError;
use crate::handlers::execution_profiles::{builtin_plain_git, preparer_dirs};
use crate::handlers::workspaces::CatalogCaller;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// The materializers this server may run: the built-in plain Git adapter and
/// descriptors of the trusted database layers.
fn registry(resolved: &config_core::Resolved) -> ProjectMaterializerRegistry {
    let mut registry = ProjectMaterializerRegistry::new();
    if let Some(builtin) = builtin_plain_git() {
        registry.register_builtin(builtin);
    }
    registry.register_from_configuration(&resolved.json, &resolved.provenance);
    registry
}

/// What one request reads: the caller, the workspace and its catalog.
struct Scope {
    org_id: String,
    workspace: ah_local_db::CatalogWorkspace,
    registry: ProjectMaterializerRegistry,
    catalog: DefinitionCatalog,
}

async fn scope(
    state: &AppState,
    team_ctx: &TeamContext,
    principal: &AuthenticatedTenantPrincipal,
    workspace_id: &str,
) -> ServerResult<Scope> {
    ah_core::workspace::WorkspaceUid::parse(workspace_id).map_err(ServerError::BadRequest)?;
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), team_ctx, principal).await?;
    caller.require(
        TeamPermission::ViewTeam,
        "reading a workspace's starting points",
    )?;
    let workspace = WorkspaceCatalog::get(tx.as_mut(), &caller.org_id, workspace_id)
        .await?
        .filter(|workspace| workspace.team_id == caller.team)
        .ok_or_else(|| ServerError::NotFound(format!("workspace {workspace_id} not found")))?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    let selectors = DbLayerSelectors {
        org_id: &caller.org_id,
        team_key: caller.team.as_deref(),
        workspace_key: Some(&workspace.uid),
        repo_key: None,
    };
    let resolved = resolve_database_configuration(&state.db, &selectors)
        .await
        .map_err(|error| ServerError::Internal(format!("cannot resolve configuration: {error}")))?;
    let registry = registry(&resolved);
    let known: BTreeSet<String> = registry.descriptors().map(|d| d.id.clone()).collect();
    let catalog = DefinitionCatalog::from_config(
        &resolved.sandbox_effective_config(),
        &workspace.uid,
        &known,
    );
    Ok(Scope {
        org_id: caller.org_id,
        workspace,
        registry,
        catalog,
    })
}

fn to_contract(entry: &CatalogEntry) -> NamedStartingPoint {
    NamedStartingPoint {
        name: entry.name.clone(),
        origin_scope: entry.origin.scope.clone(),
        origin_source: entry.origin.source.clone(),
        definition: entry.table.clone(),
        valid: entry.definition.is_some(),
        refusals: entry
            .refusals
            .iter()
            .map(|refusal| NamedStartingPointRefusal {
                field: refusal.field.clone(),
                reason: refusal.reason.as_str().to_string(),
                message: refusal.message.clone(),
            })
            .collect(),
    }
}

/// List the named starting points of a workspace of the caller's team.
#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{id}/starting-points",
    params(("id" = String, Path, description = "The workspace identity, `ws_<ULID>`")),
    responses(
        (status = 200, description = "The workspace's definitions", body = NamedStartingPointList),
        (status = 404, description = "No such workspace in the caller's team")
    ),
    tag = "workspaces"
)]
pub async fn list_named_starting_points(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
) -> ServerResult<Json<NamedStartingPointList>> {
    let scope = scope(&state, &team_ctx, &principal, &workspace_id).await?;
    Ok(Json(NamedStartingPointList {
        workspace_id: scope.workspace.uid.clone(),
        starting_points: scope.catalog.entries.values().map(to_contract).collect(),
        diagnostics: scope
            .catalog
            .diagnostics
            .iter()
            .map(|diagnostic| format!("{}: {}", diagnostic.scope, diagnostic.message))
            .collect(),
    }))
}

/// Read one named starting point of a workspace of the caller's team.
#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{id}/starting-points/{name}",
    params(
        ("id" = String, Path, description = "The workspace identity, `ws_<ULID>`"),
        ("name" = String, Path, description = "The definition's name")
    ),
    responses(
        (status = 200, description = "The definition", body = NamedStartingPoint),
        (status = 404, description = "No such workspace in the caller's team, or no such definition")
    ),
    tag = "workspaces"
)]
pub async fn get_named_starting_point(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path((workspace_id, name)): Path<(String, String)>,
) -> ServerResult<Json<NamedStartingPoint>> {
    let scope = scope(&state, &team_ctx, &principal, &workspace_id).await?;
    scope
        .catalog
        .entries
        .get(&name)
        .map(|entry| Json(to_contract(entry)))
        .ok_or_else(|| {
            ServerError::NotFound(format!(
                "workspace {workspace_id} defines no starting point {name:?}"
            ))
        })
}

/// Resolve a named starting point to its descriptor. Pure: plans from the
/// snapshot recorded for the enrolled commit and never fetches.
#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{id}/starting-points/{name}/resolution",
    params(
        ("id" = String, Path, description = "The workspace identity, `ws_<ULID>`"),
        ("name" = String, Path, description = "The definition's name")
    ),
    responses(
        (status = 200, description = "The descriptor and its cache key", body = NamedStartingPointResolution),
        (status = 404, description = "No such workspace in the caller's team, or no such definition"),
        (status = 409, description = "The workspace has no enrolled commit, or it was not resolved yet"),
        (status = 422, description = "The definition is refused, or its selection does not resolve")
    ),
    tag = "workspaces"
)]
pub async fn resolve_named_starting_point(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path((workspace_id, name)): Path<(String, String)>,
) -> ServerResult<Json<NamedStartingPointResolution>> {
    let scope = scope(&state, &team_ctx, &principal, &workspace_id).await?;
    let entry = scope.catalog.entries.get(&name).ok_or_else(|| {
        ServerError::NotFound(format!(
            "workspace {workspace_id} defines no starting point {name:?}"
        ))
    })?;
    let Some(definition) = &entry.definition else {
        return Err(ServerError::UnprocessableEntity(format!(
            "starting point {name:?} is refused: {}",
            entry.refusals.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
        )));
    };
    let commit = scope
        .workspace
        .enrollment
        .active_source()
        .and_then(|source| source.revision.clone())
        .ok_or_else(|| {
            ServerError::Conflict(format!(
                "workspace {workspace_id} has no enrolled source revision to resolve against"
            ))
        })?;
    let dirs = preparer_dirs(&state).ok_or_else(|| {
        ServerError::Conflict("this server has no project materializer directory".to_string())
    })?;
    let descriptor = scope
        .registry
        .select(&definition.materializer)
        .map_err(ServerError::UnprocessableEntity)?
        .clone();
    let snapshot = SnapshotStore::new(&dirs.state_dir)
        .latest_for_commit(&descriptor.id, &commit)
        .map_err(|error| ServerError::Internal(error.to_string()))?
        .ok_or_else(|| {
            ServerError::Conflict(format!(
                "materializer {} has not resolved the enrolled commit {commit} yet; resolving \
                 fetches, so this read does not do it (a launch or `ah workspace materialize` \
                 does)",
                descriptor.id
            ))
        })?;
    let client = ProjectMaterializerClient::new(descriptor)
        .map_err(|error| ServerError::UnprocessableEntity(error.to_string()))?;
    // Unattended: `describe` and `plan` never fall back to running unconfined.
    let options = PreparerOptions {
        fall_back_to_unconfined: false,
        ..PreparerOptions::default()
    };
    let preparer = ProjectMaterializerPreparer::new(client, dirs, options);
    let resolution = resolve_definition(definition, &preparer, &snapshot, &scope.org_id)
        .await
        .map_err(|error| ServerError::UnprocessableEntity(error.to_string()))?;
    // The incidental paths are this server's directories: never part of the
    // key, and not the caller's to see.
    let mut descriptor = resolution.descriptor.clone();
    descriptor.incidental = Default::default();
    let descriptor = serde_json::to_value(&descriptor)
        .map_err(|error| ServerError::Internal(error.to_string()))?;
    Ok(Json(NamedStartingPointResolution {
        workspace_id: scope.workspace.uid.clone(),
        name: resolution.name,
        definition_digest: resolution.definition_digest,
        cache_key: resolution.cache_key,
        descriptor,
        selected: resolution.selected,
        focus: resolution.focus.map(|focus| serde_json::to_value(focus).unwrap_or_default()),
        cache_mode: resolution.cache_mode.as_str().to_string(),
        tracked_refs: resolution.tracked_refs,
        snapshot_id: resolution.snapshot_id,
    }))
}
