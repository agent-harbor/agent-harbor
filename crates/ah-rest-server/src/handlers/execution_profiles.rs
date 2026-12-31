// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Execution profile endpoints (`specs/Execution-Profiles.md` § "API and
//! WebUI"; `specs/REST-Service/API.md` § "Execution Profiles"; campaign
//! milestone WA4).
//!
//! | Endpoint | Needs |
//! | -------- | ----- |
//! | `POST /api/v1/execution-profiles/preview` | membership of the caller's team |
//! | `POST /api/v1/execution-profiles/{name}/publish` | `ManageTeamResources` on the team |
//! | `GET /api/v1/execution-profile-revisions/{revision}` | membership of the caller's team |
//!
//! Profiles are configuration: they resolve from the caller's organization,
//! team and (when the request names one) workspace layers — the database
//! configuration fragments (`execution-profiles`) — exactly as a session of that
//! team and workspace would resolve them.
//!
//! **Preview is pure.** It reads configuration, the workspace catalog,
//! published revisions and the project materializer's recorded resolution
//! snapshots, and runs the materializer's `plan` in the pure sandbox. It never
//! resolves (fetches), clones, runs a session's process, releases a credential,
//! registers a subscription or creates a task; the server's side-effect
//! counters ([`crate::side_effects`]) count every one of those wherever it
//! happens, including the materializer preparer this module builds.
//!
//! Publication stores an immutable revision for the caller's team
//! ([`ah_execution_profiles::db::publish`]); the same definition published
//! twice is the same revision.

use crate::ServerResult;
use crate::config::{DbLayerSelectors, DeploymentMode, resolve_database_configuration};
use crate::error::ServerError;
use crate::handlers::workspaces::CatalogCaller;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::side_effects::{SideEffect, SideEffectCounters};
use crate::state::AppState;
use crate::workspace_materializers::{select_named, server_registry};
use ah_execution_profiles::db::{CatalogWorkspaces, StoredRevisions, publish};
use ah_execution_profiles::planner::MaterializerClosurePlanner;
use ah_execution_profiles::preview::{
    ClosurePlanner, PlannedClosure, PreviewContext, WorkspaceDirectory, WorkspaceRef,
    resolve_request,
};
use ah_execution_profiles::{Tenancy, normalize_revision, preview};
use ah_local_db::{TeamContext, TeamPermission};
use ah_project_materializer::registry::ProjectMaterializerRegistry;
use ah_project_materializer::{EffectObserver, PreparerDirs, PreparerEffect, PreparerOptions};
use ah_rest_api_contract::{
    ExecutionProfilePreview, ExecutionProfilePreviewRequest, ExecutionProfileRevision,
    FieldDiagnostic, PublishExecutionProfileRequest,
};
use async_trait::async_trait;
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use std::sync::Arc;

/// The tenancy launches through this server have.
fn tenancy(state: &AppState) -> Tenancy {
    tenancy_of(&state.config)
}

/// The tenancy launches through a server configured by `config` have.
pub(crate) fn tenancy_of(config: &crate::config::ServerConfig) -> Tenancy {
    match config.deployment_mode {
        DeploymentMode::MultiTenant => Tenancy::MultiTenant,
        _ => Tenancy::SingleTenant,
    }
}

/// The server's project materializer directory: the configured one, else (on
/// a single-tenant server) this user's, which `ah workspace materialize`
/// records into. A multi-tenant server has one only when it is configured.
pub(crate) fn preparer_base(state: &AppState) -> Option<std::path::PathBuf> {
    preparer_base_of(&state.config)
}

/// [`preparer_base`] of a server configured by `config`.
pub(crate) fn preparer_base_of(config: &crate::config::ServerConfig) -> Option<std::path::PathBuf> {
    match (
        &config.execution.project_materializer_dir,
        tenancy_of(config),
    ) {
        (Some(dir), _) => Some(dir.clone()),
        (None, Tenancy::SingleTenant) => ah_core::project_materializer_dir(),
        (None, Tenancy::MultiTenant) => None,
    }
}

/// The preparer directories under [`preparer_base`]: `cache/` and `state/`.
/// Previews and the workspace feed's commit sweep plan from the snapshots
/// recorded in `state/`.
pub(crate) fn preparer_dirs(state: &AppState) -> Option<PreparerDirs> {
    let base = preparer_base(state)?;
    Some(PreparerDirs {
        cache_dir: base.join("cache"),
        state_dir: base.join("state"),
    })
}

/// The closure planner of one request: the materializer each workspace names
/// ([`crate::workspace_materializers`]) over the server's preparer directory,
/// its effects counted.
pub(crate) struct ServerPlanner {
    inner: Option<Planning>,
    unavailable: String,
}

/// What planning needs: the materializers the server can run, the preparer
/// directories and the options of every preparer.
struct Planning {
    registry: ProjectMaterializerRegistry,
    dirs: PreparerDirs,
    options: PreparerOptions,
}

impl ServerPlanner {
    /// The planner of one request over the server's preparer directory.
    pub(crate) fn new(state: &AppState, resolved: &config_core::Resolved) -> Self {
        let Some(dirs) = preparer_dirs(state) else {
            return Self::unavailable("this server has no project materializer directory");
        };
        let registry = server_registry(Some(resolved));
        let counters: Arc<SideEffectCounters> = Arc::clone(&state.side_effects);
        let options = PreparerOptions {
            observer: Some(EffectObserver::new(move |effect| match effect {
                PreparerEffect::Resolve | PreparerEffect::Materialize => {
                    counters.record(SideEffect::Clone)
                }
                // A refusal is not a side effect of its own: the fetch it
                // belongs to was already counted.
                PreparerEffect::CredentialsRefused(_) => {}
            })),
            ..PreparerOptions::default()
        };
        Self {
            inner: Some(Planning {
                registry,
                dirs,
                options,
            }),
            unavailable: String::new(),
        }
    }

    /// A planner that plans nothing, and says why.
    pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            inner: None,
            unavailable: reason.into(),
        }
    }
}

#[async_trait]
impl ClosurePlanner for ServerPlanner {
    async fn plan(
        &self,
        workspace: &WorkspaceRef,
        projects: &[String],
    ) -> Result<PlannedClosure, String> {
        let Some(planning) = &self.inner else {
            return Err(self.unavailable.clone());
        };
        // The materializer the workspace names, and no other: a workspace
        // whose materializer this server cannot run is reported, never planned
        // with the plain Git one.
        let descriptor = select_named(&planning.registry, workspace.materializer.as_deref())?;
        MaterializerClosurePlanner::new(descriptor, planning.dirs.clone(), planning.options.clone())
            .plan(workspace, projects)
            .await
    }
}

/// Resolve the caller, the configuration scope and the request's workspace
/// context. Reads only.
async fn scope(
    state: &AppState,
    team_ctx: &TeamContext,
    principal: &AuthenticatedTenantPrincipal,
    workspace: Option<&str>,
) -> ServerResult<(CatalogCaller, config_core::Resolved)> {
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), team_ctx, principal).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    let workspace_uid = match workspace {
        Some(name) => Some(
            CatalogWorkspaces::new(&state.db, &caller.org_id, caller.team.as_deref())
                .find(name)
                .await
                .map_err(ServerError::NotFound)?
                .id,
        ),
        None => None,
    };
    let selectors = DbLayerSelectors {
        org_id: &caller.org_id,
        team_key: caller.team.as_deref(),
        workspace_key: workspace_uid.as_deref(),
        repo_key: None,
    };
    let resolved = resolve_database_configuration(&state.db, &selectors)
        .await
        .map_err(|error| ServerError::Internal(format!("cannot resolve configuration: {error}")))?;
    Ok((caller, resolved))
}

/// Preview a launch's execution contract. Pure.
/// The wire account inventory (`RAR6`) as the policy resolver wants it.
///
/// `ConfiguredAccount::provider` is a typed upstream provider, so an unknown
/// spelling is dropped rather than guessed: a wrong provider would route a
/// repository to the wrong account, where a missing one only leaves the
/// `provider` unknown and the account matched by name.
pub(crate) fn configured_accounts_of(
    reported: Option<&[ah_rest_api_contract::PreviewConfiguredAccount]>,
) -> Vec<ah_credentials::routing::ConfiguredAccount> {
    reported
        .unwrap_or_default()
        .iter()
        .map(|account| ah_credentials::routing::ConfiguredAccount {
            agent: account.agent.clone(),
            name: account.name.clone(),
            provider: account
                .provider
                .as_deref()
                .and_then(ah_config_types::llm_policy::UpstreamLlmProvider::from_id),
            // SDS7: a self-hosted model reports `custom:<id>` as its provider.
            custom_provider: account.provider.as_deref().and_then(|provider| {
                provider
                    .strip_prefix(ah_config_types::custom_llm_providers::CUSTOM_PROVIDER_PREFIX)
                    .map(str::to_owned)
            }),
        })
        .collect()
}

#[utoipa::path(
    post,
    path = "/api/v1/execution-profiles/preview",
    request_body = ExecutionProfilePreviewRequest,
    responses(
        (status = 200, description = "The resolved contract, closure and diagnostics", body = ExecutionProfilePreview),
        (status = 400, description = "Malformed request"),
        (status = 403, description = "Not a member of the selected team"),
        (status = 404, description = "The named workspace is not one of the caller's team")
    ),
    tag = "execution-profiles"
)]
pub async fn preview_execution_profile(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(request): Json<ExecutionProfilePreviewRequest>,
) -> ServerResult<Json<ExecutionProfilePreview>> {
    let (caller, resolved) =
        scope(&state, &team_ctx, &principal, request.workspace.as_deref()).await?;
    let config = resolved.sandbox_effective_config();
    let workspaces = CatalogWorkspaces::new(&state.db, &caller.org_id, caller.team.as_deref());
    let revisions = StoredRevisions::new(&state.db, &caller.org_id, caller.team.as_deref());
    let planner = ServerPlanner::new(&state, &resolved);
    let accounts = configured_accounts_of(request.configured_accounts.as_deref());
    let context = PreviewContext {
        config: &config,
        workspaces: &workspaces,
        planner: &planner,
        revisions: Some(&revisions),
        tenancy: tenancy(&state),
        configured_accounts: &accounts,
        // The server does not see the requester's checkout: which workspace
        // members are parked in its session root, which accounts it holds.
        // A local `ah execution-profile preview` resolves the repository LLM
        // policy; the server's preview reports the profile contract only.
        repo_llm_policy: None,
    };
    Ok(Json(preview(&context, &request).await))
}

/// The wire form of a stored revision.
fn revision_of(
    row: ah_local_db::PublishedRevision,
    created: bool,
) -> ServerResult<ExecutionProfileRevision> {
    let document = ah_execution_profiles::revision::verify_stored(&row.revision, &row.document)
        .map_err(ServerError::Internal)?;
    Ok(ExecutionProfileRevision {
        revision: row.revision,
        name: row.profile_name,
        schema_version: u32::try_from(row.schema_version).map_err(|_| {
            ServerError::Internal("a revision's schema version is out of range".into())
        })?,
        document: serde_json::to_value(&document)
            .map_err(|error| ServerError::Internal(error.to_string()))?,
        published_by: row.published_by,
        published_at: row.published_at,
        created,
    })
}

/// Refuse with the diagnostics, as `422`.
fn unprocessable(diagnostics: &[FieldDiagnostic]) -> ServerError {
    let lines: Vec<String> = diagnostics.iter().map(ToString::to_string).collect();
    ServerError::UnprocessableEntity(format!(
        "the profile cannot be published: {}",
        lines.join("; ")
    ))
}

/// Publish a profile's normalized definition as an immutable revision.
#[utoipa::path(
    post,
    path = "/api/v1/execution-profiles/{name}/publish",
    params(("name" = String, Path, description = "The profile name")),
    request_body = PublishExecutionProfileRequest,
    responses(
        (status = 201, description = "A new revision was stored", body = ExecutionProfileRevision),
        (status = 200, description = "An identical revision already existed", body = ExecutionProfileRevision),
        (status = 403, description = "The caller may not manage the team's resources, or is a session and the profile allows sudo commands"),
        (status = 404, description = "The named workspace is not one of the caller's team"),
        (status = 422, description = "The profile does not resolve to a launchable contract")
    ),
    tag = "execution-profiles"
)]
pub async fn publish_execution_profile(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    manager: Option<Extension<crate::manager_consent::ManagerCaller>>,
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: axum::http::HeaderMap,
    Json(request): Json<PublishExecutionProfileRequest>,
) -> ServerResult<(StatusCode, Json<ExecutionProfileRevision>)> {
    let (caller, resolved) =
        scope(&state, &team_ctx, &principal, request.workspace.as_deref()).await?;
    caller.require(
        TeamPermission::ManageTeamResources,
        "publishing an execution profile",
    )?;
    let config = resolved.sandbox_effective_config();
    let workspaces = CatalogWorkspaces::new(&state.db, &caller.org_id, caller.team.as_deref());
    let planner = ServerPlanner::unavailable(String::new());
    let accounts = configured_accounts_of(request.configured_accounts.as_deref());
    let context = PreviewContext {
        config: &config,
        workspaces: &workspaces,
        planner: &planner,
        revisions: None,
        tenancy: tenancy(&state),
        configured_accounts: &accounts,
        // The server does not see the requester's checkout: which workspace
        // members are parked in its session root, which accounts it holds.
        // A local `ah execution-profile preview` resolves the repository LLM
        // policy; the server's preview reports the profile contract only.
        repo_llm_policy: None,
    };
    let resolution = resolve_request(
        &context,
        &ExecutionProfilePreviewRequest {
            profile: Some(name.clone()),
            ..ExecutionProfilePreviewRequest::default()
        },
    )
    .await;
    let workspace = resolution.workspace.as_ref().map(|w| ah_rest_api_contract::PreviewWorkspace {
        id: w.id.clone(),
        name: w.name.clone(),
    });
    let normalized = normalize_revision(
        &resolution.contract,
        workspace.as_ref(),
        resolution.sandbox.as_ref(),
    )
    .map_err(|diagnostics| unprocessable(&diagnostics))?;
    crate::sudo_authority::LaunchAuthority::of_request(
        &state,
        &team_ctx,
        &principal,
        manager.as_deref(),
        &headers,
    )
    .await?
    .check_publication(&normalized.document)?;
    let (row, created) = publish(
        &state.db,
        &caller.org_id,
        caller.team.as_deref(),
        &name,
        &normalized,
        &caller.principal,
    )
    .await
    .map_err(ServerError::Internal)?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(revision_of(row, created)?)))
}

/// Read a published revision of the caller's team.
#[utoipa::path(
    get,
    path = "/api/v1/execution-profile-revisions/{revision}",
    params(("revision" = String, Path, description = "The revision (`sha256:…`)")),
    responses(
        (status = 200, description = "The revision", body = ExecutionProfileRevision),
        (status = 404, description = "No such revision in the caller's team")
    ),
    tag = "execution-profiles"
)]
pub async fn get_execution_profile_revision(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(revision): Path<String>,
) -> ServerResult<Json<ExecutionProfileRevision>> {
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    let row = StoredRevisions::new(&state.db, &caller.org_id, caller.team.as_deref())
        .get(&revision)
        .await
        .map_err(ServerError::Internal)?
        .ok_or_else(|| {
            ServerError::NotFound(format!("execution profile revision {revision} not found"))
        })?;
    Ok(Json(revision_of(row, false)?))
}

/// The execution contract a task was admitted under
/// (`specs/Execution-Profiles.md` § "Admission").
#[utoipa::path(
    get,
    path = "/api/v1/tasks/{id}/execution-contract",
    params(("id" = String, Path, description = "The task id")),
    responses(
        (status = 200, description = "The task's admitted contract", body = ah_rest_api_contract::ExecutionContractRecord),
        (status = 404, description = "No such task, or it was admitted before contracts existed")
    ),
    tag = "execution-profiles"
)]
pub async fn get_task_execution_contract(
    Extension(tenant_ctx): Extension<ah_local_db::TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<ah_rest_api_contract::ExecutionContractRecord>> {
    // The same visibility as reading the task itself.
    ah_local_db::TaskStore::for_database(state.db.as_ref(), &tenant_ctx)
        .with_team(team_ctx.team().cloned())
        .get(&ah_local_db::TaskId(task_id.clone()))
        .await
        .map_err(|error| ServerError::Internal(format!("Failed to look up task: {error}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;
    let contract =
        crate::admission::contract_for_task(&state.db, tenant_ctx.org_id().as_ref(), &task_id)
            .await?
            .ok_or_else(|| {
                ServerError::NotFound(format!("task {task_id} has no execution contract"))
            })?;
    Ok(Json(contract.record()))
}

/// The execution contract a session launches under: its own (a sub-session,
/// an operation's session), else its task's.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/execution-contract",
    params(("id" = String, Path, description = "The session id")),
    responses(
        (status = 200, description = "The session's contract", body = ah_rest_api_contract::ExecutionContractRecord),
        (status = 404, description = "No such session, or it has no contract")
    ),
    tag = "execution-profiles"
)]
pub async fn get_session_execution_contract(
    Extension(tenant_ctx): Extension<ah_local_db::TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<ah_rest_api_contract::ExecutionContractRecord>> {
    // The same visibility rule as reading the session itself.
    crate::handlers::sessions::require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let task_id = {
        let record = ah_local_db::SessionStore::for_database(state.db.as_ref(), &tenant_ctx)
            .get(&session_id)
            .await
            .map_err(|error| {
                ServerError::Internal(format!("read session {session_id}: {error}"))
            })?;
        record.and_then(|record| record.task_id)
    };
    let contract = crate::admission::contract_for_launch(
        state.db.as_ref(),
        &org_id,
        &session_id,
        task_id.as_deref(),
    )
    .await
    .map_err(ServerError::Internal)?
    .ok_or_else(|| {
        ServerError::NotFound(format!("session {session_id} has no execution contract"))
    })?;
    Ok(Json(contract.record()))
}

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None. A planner is built over a registry and refuses before it plans,
    //! so no materializer executable is started: the cases are decided by
    //! the workspace's choice of materializer alone.

    use super::*;
    use ah_project_materializer::protocol::PROTOCOL_VERSION;
    use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};

    fn planner_with(ids: &[&str]) -> ServerPlanner {
        let mut registry = ProjectMaterializerRegistry::new();
        for id in ids {
            registry.register_builtin(ProjectMaterializerDescriptor {
                id: (*id).to_string(),
                argv: vec!["/nonexistent/materializer".to_string()],
                protocol_version: PROTOCOL_VERSION,
                config: None,
                required_capabilities: Vec::new(),
                origin: DescriptorOrigin::Configuration {
                    scope: "server".to_string(),
                },
            });
        }
        let state = std::env::temp_dir().join("wa2b-server-planner-unused");
        ServerPlanner {
            inner: Some(Planning {
                registry,
                dirs: PreparerDirs {
                    cache_dir: state.join("cache"),
                    state_dir: state.join("state"),
                },
                options: PreparerOptions::default(),
            }),
            unavailable: String::new(),
        }
    }

    fn workspace(materializer: Option<&str>) -> WorkspaceRef {
        WorkspaceRef {
            id: "ws_X".to_string(),
            name: "x".to_string(),
            // No accepted source: a planner that reached the materializer
            // would fail with "no accepted source to plan from", which no
            // case below expects.
            source: None,
            materializer: materializer.map(str::to_string),
        }
    }

    /// A workspace is planned through the materializer it names, never
    /// another: one the server does not hold is reported with its name, even
    /// when other materializers are registered, and the default (none named) is
    /// plain Git.
    #[tokio::test]
    async fn a_workspace_is_planned_through_the_materializer_it_names() {
        let planner = planner_with(&["reprobuild"]);

        let error = planner.plan(&workspace(Some("ghost")), &[]).await.expect_err("not registered");
        assert!(
            error.contains("names the materializer ghost") && error.contains("cannot run"),
            "{error}"
        );
        let error = planner.plan(&workspace(None), &[]).await.expect_err("plain-git is absent");
        assert!(error.contains("plain-git"), "{error}");

        // Control: the registered one is reached (and then, having no accepted
        // source to plan from, says so: the selection itself did not refuse).
        let error = planner
            .plan(&workspace(Some("reprobuild")), &[])
            .await
            .expect_err("no accepted source");
        assert!(error.contains("no accepted source"), "{error}");
    }

    /// A planner with no preparer directory says why for every workspace.
    #[tokio::test]
    async fn an_unavailable_planner_reports_its_reason() {
        let planner =
            ServerPlanner::unavailable("this server has no project materializer directory");
        let error = planner.plan(&workspace(None), &[]).await.expect_err("unavailable");
        assert!(
            error.contains("no project materializer directory"),
            "{error}"
        );
    }
}
