// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace endpoints: the workspace catalog (`specs/Workspace-Repositories.md`
//! §"Identity"; campaign milestone WA1) and the daemon-only workspace
//! preparation endpoints.
//!
//! # The catalog
//!
//! | Endpoint                                   | Needs                                   |
//! | ------------------------------------------ | --------------------------------------- |
//! | `GET /api/v1/workspaces`                    | membership of the caller's team         |
//! | `GET /api/v1/workspaces/{id}`               | membership of the owning team           |
//! | `POST /api/v1/workspaces`                   | `ManageTeamResources` on the team       |
//! | `PUT /api/v1/workspaces/{id}/enrollment`    | `AdministerWorkspaces` on the team      |
//! | `DELETE /api/v1/workspaces/{id}/enrollment` | `AdministerWorkspaces` on the team      |
//! | `DELETE /api/v1/workspaces/{id}`            | `AdministerWorkspaces` on the team      |
//! | `GET /api/v1/workspaces/{id}/configuration` | membership of the owning team           |
//! | `GET /api/v1/workspaces/{id}/org-chart`     | membership of the owning team           |
//! | `POST /api/v1/workspaces/{id}/template`     | `AdministerWorkspaces` on the team      |
//!
//! Each workspace belongs to exactly one team: the caller's active team
//! ([`TeamContext`], re-verified against live membership by the tenant
//! middleware) when it creates or registers the workspace. The caller's team
//! role is read live, in the same signed org transaction as the statements it
//! authorizes ([`ah_local_db::team_role_on`]), and checked through the team
//! permission matrix ([`ah_local_db::team_role_grants`]). A request without an
//! active team addresses organization-level workspaces, which only an
//! organization owner or operator may (the same rule every team-scoped
//! resource follows, see [`AuthenticatedTenantPrincipal`]); a local,
//! single-user server's requests are that owner.
//!
//! Another team's workspace is reported as not found, never as forbidden, so
//! the catalog does not reveal which identities exist elsewhere. Registering
//! an identity another team holds is the one exception: the conflict is the
//! answer the client needs (`ah workspace enroll --new`), and it names no
//! other team.
//!
//! # Deletion
//!
//! Deleting a workspace removes its catalog row and, once the deleting
//! transaction committed, publishes [`WorkspaceEvent::Deleted`] on the server's
//! [`crate::workspace_events::WorkspaceEvents`], so state keyed by the
//! workspace can be retired. Its history stays: every task and session that
//! referenced it keeps its row and names the workspace by identity
//! ([`WorkspaceCatalog::delete`]).
//!
//! # The DB workspace configuration layer
//!
//! `GET /api/v1/workspaces/{id}/configuration` answers a workspace and the
//! fragments of its DB workspace layer, keyed by its `ws_<ULID>` identity; a
//! client merges them at the DB workspace scope. `GET
//! /api/v1/sessions/{id}/configuration` answers the database configuration a
//! session resolves — its organization's, team's and workspace's layers — which
//! is what the server's own session consumers read.

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use crate::workspace_events::WorkspaceEvent;
use ah_core::task_manager_wire::socket_dir;
use ah_core::workspace::WorkspaceUid;
use ah_core::workspace_prep::{
    CleanupWorkspaceRequestPayload, HostHandle, PrepareWorkspaceRequestPayload, PreparedWorkspace,
    cleanup_workspace_local, prepare_workspace_local,
};
use ah_local_db::{
    AcceptedSource, CatalogConflict, CatalogWorkspace, ConfigFragmentsStore, CreateOutcome,
    EnrollOutcome, Enrollment, EnrollmentState, FragmentScope, SourceKind, TeamContext,
    TeamPermission, TenantContext, UnenrollOutcome, WorkspaceCatalog, team_role_grants,
};
use ah_rest_api_contract::{
    ConfigurationFragment, CreateWorkspaceRequest, EnrollWorkspaceRequest, SessionConfiguration,
    Workspace, WorkspaceConfiguration, WorkspaceEnrollment, WorkspaceEnrollmentState,
    WorkspaceSourceRef,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use uuid::Uuid;

/// The longest workspace name the catalog accepts.
const MAX_NAME_LEN: usize = 200;

/// Who is calling the catalog, and what they may do there.
pub(crate) struct CatalogCaller {
    pub(crate) org_id: String,
    /// The owning team every statement is scoped to; `None` addresses the
    /// organization-level workspaces.
    pub(crate) team: Option<String>,
    /// The principal recorded on an enrollment or its revocation.
    pub(crate) principal: String,
    /// `None` for an organization owner/operator addressing organization-level
    /// workspaces (every permission); otherwise the caller's live team role.
    pub(crate) team_role: Option<String>,
}

impl CatalogCaller {
    /// Resolve the caller inside the signed org transaction `conn`, refusing a
    /// caller who cannot address the catalog scope at all.
    pub(crate) async fn resolve(
        conn: &mut sqlx::AnyConnection,
        team_ctx: &TeamContext,
        principal: &AuthenticatedTenantPrincipal,
    ) -> ServerResult<Self> {
        let org_id = team_ctx.org_id().as_str().to_string();
        match team_ctx.team() {
            Some(team) => {
                let user = principal.user_id.as_deref().ok_or_else(|| {
                    ServerError::Forbidden(
                        "the workspace catalog needs an authenticated user".into(),
                    )
                })?;
                let role = ah_local_db::team_role_on(conn, &org_id, team.as_str(), user)
                    .await
                    .map_err(|error| ServerError::Database(error.into()))?
                    .ok_or_else(|| {
                        ServerError::Forbidden("not an active member of the selected team".into())
                    })?;
                Ok(Self {
                    org_id,
                    team: Some(team.as_str().to_string()),
                    principal: user.to_string(),
                    team_role: Some(role.as_str().to_string()),
                })
            }
            None if principal.can_access_org_level_resources() => Ok(Self {
                org_id,
                team: None,
                // A local, single-user server may carry no user id: its one
                // user is the local owner.
                principal: principal.user_id.clone().unwrap_or_else(|| "local-owner".to_string()),
                team_role: None,
            }),
            None => Err(ServerError::Forbidden(
                "select a team: organization-level workspaces need an organization owner or \
                 operator"
                    .into(),
            )),
        }
    }

    /// Refuse unless the caller holds `permission` on its team.
    pub(crate) fn require(&self, permission: TeamPermission, action: &str) -> ServerResult<()> {
        let granted = match &self.team_role {
            None => true,
            Some(role) => team_role_grants(role, permission),
        };
        if granted {
            return Ok(());
        }
        tracing::warn!(
            target: "ah_audit",
            event = "workspace_catalog_denied",
            org_id = %self.org_id,
            team_id = ?self.team,
            user_id = %self.principal,
            role = ?self.team_role,
            action,
            "workspace catalog request refused"
        );
        Err(ServerError::Forbidden(match permission {
            TeamPermission::AdministerWorkspaces => format!(
                "{action} requires workspace-administration permission on the team (a team \
                 administrator)"
            ),
            _ => format!("{action} is not permitted for this team role"),
        }))
    }

    /// Whether `workspace` belongs to the caller's scope.
    pub(crate) fn owns(&self, workspace: &CatalogWorkspace) -> bool {
        workspace.team_id == self.team
    }
}

fn to_contract(workspace: CatalogWorkspace) -> Workspace {
    let record = workspace.enrollment;
    let (source, revision) = match record.source {
        Some(source) => (
            Some(WorkspaceSourceRef {
                kind: source.kind.as_str().to_string(),
                repository: source.repository,
                path: source.path,
                materializer: source.materializer,
            }),
            source.revision,
        ),
        None => (None, None),
    };
    Workspace {
        id: workspace.uid,
        name: workspace.name,
        team_id: workspace.team_id,
        created_at: workspace.created_at,
        enrollment: WorkspaceEnrollment {
            state: match record.state {
                EnrollmentState::None => WorkspaceEnrollmentState::None,
                EnrollmentState::Provisional => WorkspaceEnrollmentState::Provisional,
                EnrollmentState::Enrolled => WorkspaceEnrollmentState::Enrolled,
                EnrollmentState::Unenrolled => WorkspaceEnrollmentState::Unenrolled,
            },
            source,
            revision,
            enrolled_by: record.enrolled_by,
            enrolled_at: record.enrolled_at,
            unenrolled_by: record.unenrolled_by,
            unenrolled_at: record.unenrolled_at,
        },
    }
}

fn validate_name(name: &str) -> ServerResult<()> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name || name.len() > MAX_NAME_LEN {
        return Err(ServerError::BadRequest(format!(
            "a workspace name must be 1-{MAX_NAME_LEN} bytes without surrounding whitespace"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(ServerError::BadRequest(
            "a workspace name must not contain control characters".into(),
        ));
    }
    // Session-Handles.md SH-AREQ9: a workspace's name is the slug a
    // `workspace` handle scope is qualified by, and `responsibility` is never
    // a qualifier.
    ah_domain_types::session_handle::check_scope_slug(name)
        .map_err(|reserved| ServerError::BadRequest(reserved.to_string()))?;
    Ok(())
}

pub(crate) fn validate_uid(raw: &str) -> ServerResult<()> {
    WorkspaceUid::parse(raw).map(|_| ()).map_err(ServerError::BadRequest)
}

/// A repository or file path of a workspace source: relative, `/`-separated,
/// inside the workspace.
fn validate_relative_path(what: &str, raw: &str) -> ServerResult<()> {
    let bad = raw.is_empty()
        || raw.starts_with('/')
        || raw.contains('\\')
        || raw.contains('\0')
        || (raw != "." && raw.split('/').any(|part| matches!(part, "" | "." | "..")));
    if bad {
        return Err(ServerError::BadRequest(format!(
            "the source {what} {raw:?} must be a relative path inside the workspace"
        )));
    }
    Ok(())
}

/// The source an enrollment request accepts, validated.
fn accepted_source(request: &EnrollWorkspaceRequest) -> ServerResult<AcceptedSource> {
    let source = &request.source;
    let kind = SourceKind::parse(&source.kind).map_err(|_| {
        ServerError::BadRequest(format!(
            "unknown workspace source kind {:?} (root, dedicated or db-only)",
            source.kind
        ))
    })?;
    if let Some(revision) = &request.revision {
        let full = (revision.len() == 40 || revision.len() == 64)
            && revision.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !full {
            return Err(ServerError::BadRequest(format!(
                "revision {revision:?} is not a full commit id (40 or 64 lowercase hexadecimal \
                 characters)"
            )));
        }
    }
    match kind {
        SourceKind::DbOnly => {
            if source.repository.is_some() || source.path.is_some() || request.revision.is_some() {
                return Err(ServerError::BadRequest(
                    "a db-only source has no repository, path or revision".into(),
                ));
            }
        }
        SourceKind::Root | SourceKind::Dedicated => {
            let (Some(repository), Some(path)) = (&source.repository, &source.path) else {
                return Err(ServerError::BadRequest(format!(
                    "a {} source names its repository and path",
                    kind.as_str()
                )));
            };
            validate_relative_path("repository", repository)?;
            validate_relative_path("path", path)?;
            if kind == SourceKind::Root && repository != "." {
                return Err(ServerError::BadRequest(
                    "the root source's repository is the root checkout, `.`".into(),
                ));
            }
        }
    }
    // Only the id's shape is checked here: whether this server can run the
    // materializer is not an enrollment's business (the workspace is accepted,
    // and the feed sweep and previews report one the server cannot run).
    if let Some(materializer) = source
        .materializer
        .as_deref()
        .filter(|id| !ah_project_materializer::registry::is_valid_id(id))
    {
        return Err(ServerError::BadRequest(format!(
            "materializer {materializer:?} is not an id: lowercase letters, digits, '-' and '_', \
             at most 64"
        )));
    }
    Ok(AcceptedSource {
        kind,
        repository: request.source.repository.clone(),
        path: request.source.path.clone(),
        revision: request.revision.clone(),
        materializer: request.source.materializer.clone(),
    })
}

fn conflict(conflict: CatalogConflict, uid: &str, name: &str) -> ServerError {
    ServerError::Conflict(match conflict {
        CatalogConflict::NameTaken => {
            format!("the team already has a different workspace named {name:?}")
        }
        CatalogConflict::IdBoundElsewhere => format!(
            "workspace id {uid} is registered to another team. It is a different workspace; \
             enroll this checkout under a new identity with `ah workspace enroll --new`"
        ),
    })
}

/// List the workspaces of the caller's team.
#[utoipa::path(
    get,
    path = "/api/v1/workspaces",
    responses(
        (status = 200, description = "The workspaces the caller's team owns", body = [Workspace]),
        (status = 403, description = "The caller is not a member of the selected team")
    ),
    tag = "workspaces"
)]
pub async fn list_workspaces(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
) -> ServerResult<Json<Vec<Workspace>>> {
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    caller.require(TeamPermission::ViewTeam, "listing workspaces")?;
    let workspaces =
        WorkspaceCatalog::list(tx.as_mut(), &caller.org_id, caller.team.as_deref()).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    Ok(Json(workspaces.into_iter().map(to_contract).collect()))
}

/// Read one workspace of the caller's team.
#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{id}",
    params(("id" = String, Path, description = "The workspace identity, `ws_<ULID>`")),
    responses(
        (status = 200, description = "The workspace", body = Workspace),
        (status = 404, description = "No such workspace in the caller's team")
    ),
    tag = "workspaces"
)]
pub async fn get_workspace(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
) -> ServerResult<Json<Workspace>> {
    validate_uid(&workspace_id)?;
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    caller.require(TeamPermission::ViewTeam, "reading a workspace")?;
    let workspace = WorkspaceCatalog::get(tx.as_mut(), &caller.org_id, &workspace_id)
        .await?
        .filter(|workspace| caller.owns(workspace))
        .ok_or_else(|| ServerError::NotFound(format!("workspace {workspace_id} not found")))?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    Ok(Json(to_contract(workspace)))
}

/// Create an unenrolled workspace owned by the caller's team.
#[utoipa::path(
    post,
    path = "/api/v1/workspaces",
    request_body = CreateWorkspaceRequest,
    responses(
        (status = 201, description = "The new workspace", body = Workspace),
        (status = 403, description = "The caller may not create workspaces for the team"),
        (status = 409, description = "The team already has a workspace with this name")
    ),
    tag = "workspaces"
)]
pub async fn create_workspace(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(request): Json<CreateWorkspaceRequest>,
) -> ServerResult<(StatusCode, Json<Workspace>)> {
    validate_name(&request.name)?;
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    caller.require(TeamPermission::ManageTeamResources, "creating a workspace")?;
    let uid = WorkspaceUid::generate();
    let outcome = WorkspaceCatalog::create(
        tx.as_mut(),
        &caller.org_id,
        caller.team.as_deref(),
        uid.as_str(),
        &request.name,
    )
    .await?;
    let workspace = match outcome {
        CreateOutcome::Created(workspace) => *workspace,
        CreateOutcome::Conflict(kind) => return Err(conflict(kind, uid.as_str(), &request.name)),
    };
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    Ok((StatusCode::CREATED, Json(to_contract(workspace))))
}

/// Enroll a workspace for the caller's team, registering its identity when the
/// catalog does not have it yet.
#[utoipa::path(
    put,
    path = "/api/v1/workspaces/{id}/enrollment",
    params(("id" = String, Path, description = "The workspace identity, `ws_<ULID>`")),
    request_body = EnrollWorkspaceRequest,
    responses(
        (status = 200, description = "The enrolled workspace", body = Workspace),
        (status = 400, description = "An invalid identity, name, source or revision"),
        (status = 403, description = "The caller lacks workspace-administration permission"),
        (status = 409, description = "The identity belongs to another team, or the name is taken")
    ),
    tag = "workspaces"
)]
pub async fn enroll_workspace(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
    Json(request): Json<EnrollWorkspaceRequest>,
) -> ServerResult<Json<Workspace>> {
    validate_uid(&workspace_id)?;
    validate_name(&request.name)?;
    let source = accepted_source(&request)?;
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    caller.require(
        TeamPermission::AdministerWorkspaces,
        "enrolling a workspace",
    )?;
    let outcome = WorkspaceCatalog::enroll(
        tx.as_mut(),
        &caller.org_id,
        caller.team.as_deref(),
        &workspace_id,
        Enrollment {
            name: &request.name,
            source: &source,
            principal: &caller.principal,
            state: EnrollmentState::Enrolled,
        },
    )
    .await?;
    let workspace = match outcome {
        EnrollOutcome::Enrolled { workspace, created } => {
            tracing::info!(
                target: "ah_audit",
                event = "workspace_enrolled",
                org_id = %caller.org_id,
                team_id = ?caller.team,
                user_id = %caller.principal,
                workspace_id = %workspace_id,
                registered = created,
                revision = ?source.revision,
                "workspace enrolled"
            );
            *workspace
        }
        EnrollOutcome::Conflict(kind) => {
            return Err(conflict(kind, &workspace_id, &request.name));
        }
    };
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    Ok(Json(to_contract(workspace)))
}

/// Revoke a workspace's enrollment. The workspace, and every task and session
/// that references it, remain.
#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{id}/enrollment",
    params(("id" = String, Path, description = "The workspace identity, `ws_<ULID>`")),
    responses(
        (status = 200, description = "The workspace, unenrolled", body = Workspace),
        (status = 403, description = "The caller lacks workspace-administration permission"),
        (status = 404, description = "No such workspace in the caller's team"),
        (status = 409, description = "The workspace is not enrolled")
    ),
    tag = "workspaces"
)]
pub async fn unenroll_workspace(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
) -> ServerResult<Json<Workspace>> {
    validate_uid(&workspace_id)?;
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    caller.require(
        TeamPermission::AdministerWorkspaces,
        "unenrolling a workspace",
    )?;
    let not_found = || ServerError::NotFound(format!("workspace {workspace_id} not found"));
    let existing = WorkspaceCatalog::get(tx.as_mut(), &caller.org_id, &workspace_id)
        .await?
        .filter(|workspace| caller.owns(workspace))
        .ok_or_else(not_found)?;
    let workspace = match WorkspaceCatalog::unenroll(
        tx.as_mut(),
        &caller.org_id,
        &existing.uid,
        &caller.principal,
    )
    .await?
    {
        UnenrollOutcome::Unenrolled(workspace) => *workspace,
        UnenrollOutcome::NotEnrolled(_) => {
            return Err(ServerError::Conflict(format!(
                "workspace {workspace_id} is not enrolled"
            )));
        }
        UnenrollOutcome::NotFound => return Err(not_found()),
    };
    tracing::info!(
        target: "ah_audit",
        event = "workspace_unenrolled",
        org_id = %caller.org_id,
        team_id = ?caller.team,
        user_id = %caller.principal,
        workspace_id = %workspace_id,
        "workspace enrollment revoked"
    );
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    Ok(Json(to_contract(workspace)))
}

/// Delete a workspace of the caller's team from the catalog. Its tasks and
/// sessions remain; subscribers to workspace events observe its deletion.
#[utoipa::path(
    delete,
    path = "/api/v1/workspaces/{id}",
    params(("id" = String, Path, description = "The workspace identity, `ws_<ULID>`")),
    responses(
        (status = 200, description = "The deleted workspace, as it was", body = Workspace),
        (status = 403, description = "The caller lacks workspace-administration permission"),
        (status = 404, description = "No such workspace in the caller's team")
    ),
    tag = "workspaces"
)]
pub async fn delete_workspace(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
) -> ServerResult<Json<Workspace>> {
    validate_uid(&workspace_id)?;
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    caller.require(TeamPermission::AdministerWorkspaces, "deleting a workspace")?;
    let not_found = || ServerError::NotFound(format!("workspace {workspace_id} not found"));
    let existing = WorkspaceCatalog::get(tx.as_mut(), &caller.org_id, &workspace_id)
        .await?
        .filter(|workspace| caller.owns(workspace))
        .ok_or_else(not_found)?;
    let deleted = WorkspaceCatalog::delete(tx.as_mut(), &caller.org_id, &existing.uid)
        .await?
        .ok_or_else(not_found)?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    tracing::info!(
        target: "ah_audit",
        event = "workspace_deleted",
        org_id = %caller.org_id,
        team_id = ?caller.team,
        user_id = %caller.principal,
        workspace_id = %workspace_id,
        "workspace deleted from the catalog"
    );
    // Published only now that the deletion is durable, so no subscriber
    // retires state for a deletion that was rolled back.
    state.workspace_events.publish(WorkspaceEvent::Deleted {
        org_id: caller.org_id.clone(),
        team_id: deleted.team_id.clone(),
        workspace_id: deleted.uid.clone(),
    });
    Ok(Json(to_contract(deleted)))
}

/// Read a workspace of the caller's team and its DB workspace configuration
/// layer.
#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{id}/configuration",
    params(("id" = String, Path, description = "The workspace identity, `ws_<ULID>`")),
    responses(
        (status = 200, description = "The workspace and its DB workspace layer", body = WorkspaceConfiguration),
        (status = 404, description = "No such workspace in the caller's team")
    ),
    tag = "workspaces"
)]
pub async fn get_workspace_configuration(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
) -> ServerResult<Json<WorkspaceConfiguration>> {
    validate_uid(&workspace_id)?;
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    caller.require(
        TeamPermission::ViewTeam,
        "reading a workspace's configuration",
    )?;
    let workspace = WorkspaceCatalog::get(tx.as_mut(), &caller.org_id, &workspace_id)
        .await?
        .filter(|workspace| caller.owns(workspace))
        .ok_or_else(|| ServerError::NotFound(format!("workspace {workspace_id} not found")))?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    let fragments = ConfigFragmentsStore::for_database(state.db.as_ref())
        .list_fragments(&caller.org_id, FragmentScope::Workspace, &workspace.uid)
        .await
        .map_err(|error| {
            ServerError::Internal(format!("failed to read the DB workspace layer: {error}"))
        })?
        .into_iter()
        .map(|fragment| ConfigurationFragment {
            fragment_name: fragment.fragment_name,
            document: fragment.document,
            enforced: fragment.enforced,
        })
        .collect();
    Ok(Json(WorkspaceConfiguration {
        workspace: to_contract(workspace),
        fragments,
    }))
}

/// Read the workspace's Org-Chart & Heartbeat projection
/// (`specs/Workspace-Templates.md` §"REST API Contract").
///
/// The projection is a deterministic function of the workspace's resolved
/// database configuration (the org, team and workspace layers: `org`,
/// `workspace_template`, `question_automation`, `extensions`, `schedules`,
/// `triggers`) and the applied template's manifest, joined with the scheduler's
/// state for the declared schedules. A workspace with no live state still
/// renders its structure and declared cadences; `liveSources` reports which
/// live sources were consulted. No persistent-session store exists yet, so
/// `oracles[].live` is absent.
///
/// The spend comes from the ledger through the dispatch gate's own
/// measurement (`crate::workspace_breaker::measure`, Spend Circuit-Breakers
/// M8): the breaker's state, ceilings in force and per-window figures are what
/// a dispatch into the workspace would weigh at this instant, and the
/// measurement records a transition of `workspace_breaker_states` (and pages a
/// recorded trip) exactly as a dispatch's does. Each role's spend this month
/// is its `role` scope rollup. When the ledger cannot be read the chart is
/// still drawn: `liveSources.spendLedger` is `false`, a configured breaker is
/// `unobserved` and no role carries `periodSpend`.
///
/// `422` when the resolved configuration does not validate (the chart is never
/// drawn from a configuration the authority decisions would refuse).
#[utoipa::path(
    get,
    path = "/api/v1/workspaces/{id}/org-chart",
    params(("id" = String, Path, description = "The workspace identity, `ws_<ULID>`")),
    responses(
        (status = 200, description = "The workspace's org-chart and heartbeat projection", body = ah_rest_api_contract::org::WorkspaceOrgChartResponse),
        (status = 404, description = "No such workspace in the caller's team"),
        (status = 422, description = "The workspace's resolved organization or schedules do not validate")
    ),
    tag = "workspaces"
)]
pub async fn get_workspace_org_chart(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
) -> ServerResult<Json<ah_rest_api_contract::org::WorkspaceOrgChartResponse>> {
    use super::workspace_org_chart::{read_schedule_live, template_info_for};
    use ah_org_context::org_chart::{OrgChartLive, project_org_chart};

    validate_uid(&workspace_id)?;
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    caller.require(TeamPermission::ViewTeam, "reading a workspace's org-chart")?;
    let workspace = WorkspaceCatalog::get(tx.as_mut(), &caller.org_id, &workspace_id)
        .await?
        .filter(|workspace| caller.owns(workspace))
        .ok_or_else(|| ServerError::NotFound(format!("workspace {workspace_id} not found")))?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;

    // The configuration layers the workspace resolves: its organization's, its
    // team's and its own.
    let selectors = crate::config::DbLayerSelectors {
        org_id: &caller.org_id,
        team_key: workspace.team_id.as_deref(),
        workspace_key: Some(&workspace.uid),
        repo_key: None,
    };
    let resolved = crate::config::resolve_database_configuration(&state.db, &selectors)
        .await
        .map_err(|error| {
            ServerError::Internal(format!(
                "failed to resolve the workspace's configuration: {error}"
            ))
        })?;
    let config = resolved.json;

    let schedule_ids: Vec<String> = config
        .get("schedules")
        .and_then(|schedules| schedules.as_object())
        .map(|schedules| schedules.keys().cloned().collect())
        .unwrap_or_default();
    let mut live = OrgChartLive {
        schedules: read_schedule_live(&state, team_ctx.tenant(), &workspace.uid, &schedule_ids)
            .await?,
        ..Default::default()
    };
    live.sources.scheduled_tasks = true;
    read_spend_live(&state, &caller.org_id, &workspace.uid, &config, &mut live).await;

    let template = template_info_for(&config).await;
    let chart = project_org_chart(Some(&workspace.uid), &config, template.as_ref(), &live)
        .map_err(|error| ServerError::UnprocessableEntity(error.to_string()))?;
    Ok(Json(chart))
}

/// Fill `live` with the workspace breaker's ledger measurement and each
/// configured role's spend this month, or leave the spend unread (logged) when
/// the ledger, or the configuration the measurement resolves, cannot be read:
/// the chart then says the ledger was not read rather than showing a figure.
async fn read_spend_live(
    state: &AppState,
    org_id: &str,
    workspace_uid: &str,
    config: &serde_json::Value,
    live: &mut ah_org_context::org_chart::OrgChartLive,
) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    // The roles the projection draws are the configured `[[org.roles]]`; a
    // malformed `org` makes the projection answer 422, so no id is lost here.
    let role_ids: Vec<String> = config
        .get("org")
        .and_then(|org| org.get("roles"))
        .and_then(|roles| roles.as_array())
        .map(|roles| {
            roles
                .iter()
                .filter_map(|role| role.get("id").and_then(|id| id.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let read = async {
        let breaker =
            crate::workspace_breaker::measure_boxed(state, org_id, workspace_uid, now_ms).await?;
        let roles = Box::pin(crate::workspace_breaker::role_month_spend(
            state, org_id, &role_ids, now_ms,
        ))
        .await?;
        ServerResult::Ok((breaker, roles))
    };
    match read.await {
        Ok((breaker, roles)) => {
            live.spent = Some(breaker.spent);
            live.top_ups = ah_org_context::org_chart::BreakerTopUps {
                daily_usd: ah_org_context::usd_of_microdollars(breaker.daily.top_ups_microdollars),
                monthly_usd: ah_org_context::usd_of_microdollars(
                    breaker.monthly.top_ups_microdollars,
                ),
            };
            live.role_spent_microdollars = Some(roles);
            live.sources.spend_ledger = true;
        }
        Err(error) => tracing::warn!(
            org_id,
            workspace_uid,
            "the org-chart is drawn without spend: the spend ledger could not be read: {error}"
        ),
    }
}

/// Apply a Workspace Template to a workspace this server hosts, or preview the
/// application (`specs/Workspace-Templates.md` §"Server-Side Template Apply").
///
/// The server-side `ah workspace init --template [--dry-run]`: it writes
/// `.agents/workspace.toml`, the template's directories and starter READMEs in
/// the checkout the server hosts for the workspace, through the same planner and
/// merge as the CLI ([`ah_workspace_template::plan_and_apply`]). The caller needs
/// `AdministerWorkspaces` on the workspace's team (an organization owner or
/// operator, which is the single local user, for an organization-level
/// workspace); a dry run needs the same, because the plan shows the file's
/// current values. The request names no path (see
/// [`super::workspace_template_apply`], "Path trust").
///
/// `404` when the workspace is not the caller's team's (another team's is not
/// revealed), `409` when this server does not host the workspace's checkout, and
/// `422` when the planner refuses the request (unknown template, bad override,
/// pinned key, symlinked managed path, invalid merged organization), in which
/// case nothing was written.
#[utoipa::path(
    post,
    path = "/api/v1/workspaces/{id}/template",
    params(("id" = String, Path, description = "The workspace identity, `ws_<ULID>`")),
    request_body = ah_rest_api_contract::org::ApplyWorkspaceTemplateRequest,
    responses(
        (status = 200, description = "The plan and, unless a dry run, what was applied", body = ah_rest_api_contract::org::ApplyWorkspaceTemplateResponse),
        (status = 400, description = "A malformed identity or override key"),
        (status = 403, description = "The caller may not administer the team's workspaces"),
        (status = 404, description = "No such workspace in the caller's team"),
        (status = 409, description = "This server does not host the workspace's checkout"),
        (status = 422, description = "The planner refused the template, an override or the workspace state; nothing was written")
    ),
    tag = "workspaces"
)]
pub async fn apply_workspace_template(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
    Json(request): Json<ah_rest_api_contract::org::ApplyWorkspaceTemplateRequest>,
) -> ServerResult<Json<ah_rest_api_contract::org::ApplyWorkspaceTemplateResponse>> {
    use super::workspace_template_apply::{apply_hosted_template, hosted_workspace_root};

    validate_uid(&workspace_id)?;
    if request.template.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "template must name a workspace template".into(),
        ));
    }
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), &team_ctx, &principal).await?;
    caller.require(
        TeamPermission::AdministerWorkspaces,
        "applying a template to a workspace",
    )?;
    // Fail closed on the tenant before anything about the host is consulted: a
    // workspace of another team (or organization) is not found.
    let workspace = WorkspaceCatalog::get(tx.as_mut(), &caller.org_id, &workspace_id)
        .await?
        .filter(|workspace| caller.owns(workspace))
        .ok_or_else(|| ServerError::NotFound(format!("workspace {workspace_id} not found")))?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;

    let root = hosted_workspace_root(&state.config, &workspace.uid)?;

    // The pins of the layers above the workspace file: a key an administrator
    // enforced is refused, as `ah config set` refuses it.
    let selectors = crate::config::DbLayerSelectors {
        org_id: &caller.org_id,
        team_key: workspace.team_id.as_deref(),
        workspace_key: Some(&workspace.uid),
        repo_key: None,
    };
    let resolved = crate::config::resolve_database_configuration(&state.db, &selectors)
        .await
        .map_err(|error| {
            ServerError::Internal(format!(
                "failed to resolve the workspace's configuration: {error}"
            ))
        })?;
    let pins = resolved.provenance;

    let template_name = request.template.clone();
    let dry_run = request.dry_run;
    // Discovering the built-ins reads the ah-lib chain, and the apply writes the
    // disk: blocking work.
    let response = tokio::task::spawn_blocking(move || {
        let store = ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(
            ah_extensions::store::extensions_store_roots(),
        );
        apply_hosted_template(&root, &request, &pins, &store)
    })
    .await
    .map_err(|error| ServerError::Internal(format!("applying the template failed: {error}")))??;

    tracing::info!(
        target: "ah_audit",
        event = "workspace_template_applied",
        org_id = %caller.org_id,
        team_id = ?caller.team,
        user_id = %caller.principal,
        workspace = %workspace.uid,
        template = %template_name,
        dry_run,
        configuration_changed = response
            .applied
            .as_ref()
            .and_then(|applied| applied.get("configuration_changed"))
            .and_then(serde_json::Value::as_bool),
        "workspace template applied"
    );
    Ok(Json(response))
}

/// The workspace `uid` names, when it is a workspace of the caller's scope
/// (its active team, or the organization level without one); `400` for an
/// identity that does not parse and `404` otherwise — another team's workspace
/// is not found. Used where a request selects a workspace by identity: the
/// DB workspace scope of the Extensions defaults, a task's workspace.
pub(crate) async fn workspace_in_caller_scope(
    state: &AppState,
    team_ctx: &TeamContext,
    uid: &str,
) -> ServerResult<CatalogWorkspace> {
    validate_uid(uid)?;
    let org_id = team_ctx.org_id().as_str();
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let workspace = WorkspaceCatalog::get(tx.as_mut(), org_id, uid).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    let team = team_ctx.team().map(|team| team.as_str());
    workspace
        .filter(|workspace| workspace.team_id.as_deref() == team)
        .ok_or_else(|| ServerError::NotFound(format!("workspace {uid} not found")))
}

/// Read the database configuration a session resolves.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/configuration",
    params(("id" = String, Path, description = "The session id")),
    responses(
        (status = 200, description = "The session's resolved database configuration", body = SessionConfiguration),
        (status = 404, description = "No such session")
    ),
    tag = "sessions"
)]
pub async fn get_session_configuration(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SessionConfiguration>> {
    // The same visibility rule as reading the session itself.
    crate::handlers::sessions::require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let scope = crate::config::session_config_scope(&state.db, &org_id, &session_id)
        .await?
        .ok_or_else(|| ServerError::NotFound(format!("session {session_id} not found")))?;
    let selectors = crate::config::DbLayerSelectors::for_session(&scope);
    let resolved = crate::config::resolve_database_configuration(&state.db, &selectors)
        .await
        .map_err(|error| {
            ServerError::Internal(format!(
                "failed to resolve the session's configuration: {error}"
            ))
        })?;
    let origins = resolved
        .provenance
        .winner
        .iter()
        .filter(|(_, scope)| scope.is_database())
        .map(|(key, scope)| (key.clone(), scope.policy_tag().to_string()))
        .collect();
    Ok(Json(SessionConfiguration {
        session_id,
        team_id: scope.team_id.clone(),
        workspace_id: scope.workspace_uid.clone(),
        document: crate::config::database_values(&resolved),
        origins,
        fragments: resolved.provenance.fragment.clone(),
    }))
}

/// Prepare a writable workspace on this REST server's executor side.
///
/// This is the REST peer of the daemon control-plane `PrepareWorkspace`
/// RPC. The request/response bodies reuse `ah_core::workspace_prep` so
/// the local RPC and remote REST path agree on JSON structure.
///
/// This endpoint is daemon orchestration surface, not tenant-facing
/// API surface: its payload contains server-side filesystem paths and
/// causes workspace preparation on the REST server's executor side.
/// Multi-tenant deployments reject it so authenticated tenants cannot
/// probe or mutate arbitrary server-side workspaces.
pub async fn prepare_workspace(
    State(state): State<AppState>,
    Json(payload): Json<PrepareWorkspaceRequestPayload>,
) -> ServerResult<Json<PreparedWorkspace>> {
    reject_daemon_workspace_endpoint_in_multi_tenant(&state, "workspaces/prepare")?;
    prepare_workspace_impl(payload).await
}

async fn prepare_workspace_impl(
    payload: PrepareWorkspaceRequestPayload,
) -> ServerResult<Json<PreparedWorkspace>> {
    let mut prepared = prepare_workspace_local(&payload)
        .await
        .map_err(|err| ServerError::BadRequest(format!("prepare workspace failed: {err}")))?;

    prepared.host_handle = HostHandle::Remote {
        executor_id: remote_executor_id(),
        session_socket_path: reserved_session_socket_path(&payload),
    };

    Ok(Json(prepared))
}

/// Clean up a workspace previously created by [`prepare_workspace`].
///
/// Like [`prepare_workspace`], this endpoint shells out against
/// server-side filesystem paths and is only available in single-user
/// daemon/executor topologies.
pub async fn cleanup_workspace(
    State(state): State<AppState>,
    Json(payload): Json<CleanupWorkspaceRequestPayload>,
) -> ServerResult<Json<()>> {
    reject_daemon_workspace_endpoint_in_multi_tenant(&state, "workspaces/cleanup")?;
    cleanup_workspace_impl(payload).await
}

async fn cleanup_workspace_impl(payload: CleanupWorkspaceRequestPayload) -> ServerResult<Json<()>> {
    cleanup_workspace_local(&payload.cleanup_token, &payload.exec_path)
        .await
        .map_err(|err| ServerError::BadRequest(format!("cleanup workspace failed: {err}")))?;
    Ok(Json(()))
}

fn reject_daemon_workspace_endpoint_in_multi_tenant(
    state: &AppState,
    endpoint: &str,
) -> ServerResult<()> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        tracing::warn!(
            endpoint,
            "rejected tenant-facing call to daemon workspace endpoint in multi-tenant mode"
        );
        return Err(ServerError::Forbidden(format!(
            "{endpoint} is a daemon-only endpoint and is not exposed to tenants in multi-tenant mode"
        )));
    }
    Ok(())
}

fn remote_executor_id() -> String {
    std::env::var("AH_EXECUTOR_ID")
        .ok()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| format!("local-{}", std::process::id()))
}

fn reserved_session_socket_path(payload: &PrepareWorkspaceRequestPayload) -> std::path::PathBuf {
    let name = payload
        .task_id
        .as_deref()
        .map(sanitize_socket_component)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| Uuid::new_v4().simple().to_string());

    socket_dir().join(format!("sess-prep-{name}.sock"))
}

fn sanitize_socket_component(input: &str) -> String {
    input
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .take(48)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::WorkingCopyMode;
    use ah_core::task_manager::StartingPoint;

    fn caller_with_role(role: Option<&str>) -> CatalogCaller {
        CatalogCaller {
            org_id: "org".into(),
            team: role.map(|_| "team".to_string()),
            principal: "user".into(),
            team_role: role.map(str::to_string),
        }
    }

    /// Applying a template needs `AdministerWorkspaces`: a team administrator,
    /// or the organization owner/operator (`team_role == None`) such as the
    /// local single user; a member, a viewer and an unknown role are refused.
    #[test]
    fn applying_a_template_needs_workspace_administration() {
        let action = "applying a template to a workspace";
        for allowed in [Some("team_admin"), None] {
            caller_with_role(allowed)
                .require(TeamPermission::AdministerWorkspaces, action)
                .unwrap_or_else(|error| panic!("{allowed:?} must be allowed: {error:?}"));
        }
        for refused in ["member", "viewer", "intern", ""] {
            let error = caller_with_role(Some(refused))
                .require(TeamPermission::AdministerWorkspaces, action)
                .expect_err("refused");
            assert!(
                matches!(error, ServerError::Forbidden(_)),
                "{refused}: {error:?}"
            );
        }
    }

    fn enroll_request(
        kind: &str,
        repository: Option<&str>,
        path: Option<&str>,
        revision: Option<&str>,
    ) -> EnrollWorkspaceRequest {
        EnrollWorkspaceRequest {
            name: "ws".to_string(),
            source: WorkspaceSourceRef {
                kind: kind.to_string(),
                repository: repository.map(str::to_string),
                path: path.map(str::to_string),
                materializer: None,
            },
            revision: revision.map(str::to_string),
        }
    }

    /// An enrollment accepts only a source that stays inside the workspace and
    /// a full commit id: anything else would let the request name a file or a
    /// revision the trust rule cannot pin.
    #[test]
    #[serial_test::parallel(env)]
    fn enrollment_source_and_revision_are_validated() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        let accepted = [
            enroll_request(
                "root",
                Some("."),
                Some(".agents/workspace.toml"),
                Some(full),
            ),
            enroll_request("root", Some("."), Some(".agents/workspace.toml"), None),
            enroll_request(
                "dedicated",
                Some("config"),
                Some("agents/ws.toml"),
                Some(full),
            ),
            enroll_request("db-only", None, None, None),
        ];
        for request in &accepted {
            assert!(accepted_source(request).is_ok(), "{request:?}");
        }
        let refused = [
            enroll_request(
                "root",
                Some("."),
                Some(".agents/workspace.toml"),
                Some("main"),
            ),
            enroll_request(
                "root",
                Some("."),
                Some(".agents/workspace.toml"),
                Some(&full[..12]),
            ),
            enroll_request(
                "root",
                Some("member"),
                Some(".agents/workspace.toml"),
                Some(full),
            ),
            enroll_request("dedicated", Some("../outside"), Some("ws.toml"), Some(full)),
            enroll_request("dedicated", Some("/abs"), Some("ws.toml"), Some(full)),
            enroll_request("dedicated", Some("config"), Some("a//b"), Some(full)),
            enroll_request("dedicated", Some("./config"), Some("ws.toml"), Some(full)),
            enroll_request("dedicated", Some("config"), Some("a/./b"), Some(full)),
            enroll_request("dedicated", Some("config"), None, Some(full)),
            enroll_request("db-only", Some("."), None, None),
            enroll_request("db-only", None, None, Some(full)),
            enroll_request("git", Some("."), Some("x"), Some(full)),
        ];
        for request in &refused {
            assert!(
                accepted_source(request).is_err(),
                "{request:?} was accepted"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn workspace_names_and_ids_are_validated() {
        assert!(validate_name("my-workspace").is_ok());
        for bad in ["", " padded", "line\nbreak"] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_name(&"x".repeat(MAX_NAME_LEN + 1)).is_err());
        assert!(validate_uid(WorkspaceUid::generate().as_str()).is_ok());
        assert!(validate_uid("ws_not-a-ulid").is_err());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prepare_workspace_inplace_returns_remote_handle() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let payload = PrepareWorkspaceRequestPayload {
            repo_path: tmp.path().to_path_buf(),
            starting_point: StartingPoint::RepositoryBranch {
                repository: tmp.path().to_string_lossy().to_string(),
                branch: "main".to_string(),
            },
            working_copy_mode: WorkingCopyMode::InPlace,
            fs_snapshots: None,
            task_id: Some("task/with spaces".to_string()),
        };

        let Json(prepared) = prepare_workspace_impl(payload).await.expect("prepare workspace");

        assert_eq!(prepared.path, tmp.path());
        match prepared.host_handle {
            HostHandle::Remote {
                executor_id,
                session_socket_path,
            } => {
                assert!(!executor_id.is_empty());
                assert!(session_socket_path.ends_with("sess-prep-taskwithspaces.sock"));
            }
            HostHandle::Local => panic!("REST prepare endpoint must return a remote host handle"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_workspace_empty_token_is_noop() {
        let payload = CleanupWorkspaceRequestPayload {
            cleanup_token: String::new(),
            exec_path: std::env::temp_dir(),
        };

        let _ = cleanup_workspace_impl(payload).await.expect("cleanup workspace");
    }
}
