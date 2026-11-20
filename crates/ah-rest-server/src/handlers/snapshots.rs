// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS task-management snapshot REST endpoints.

use crate::{
    agentharborfs_snapshots::CreateAgentHarborFsSnapshot,
    config::DeploymentMode,
    error::{ServerError, ServerResult},
    handlers::agentharborfs::{
        allow_unscoped_agentharborfs, require_agentharborfs_branch_reference_access,
        require_agentharborfs_snapshot_access, tenant_id_string,
    },
    handlers::tasks::validate_workspace_path,
    middleware::tenant::{AuthenticatedTenantPrincipal, request_can_access_team_scope},
    state::AppState,
};
use ah_local_db::{RepoStore, SessionStore as DbSessionStore, TeamContext, TenantContext};
use ah_rest_api_contract::redaction::RedactionPolicy;
use ah_rest_api_contract::{
    CreateSnapshotRequest, DeleteSnapshotResponse, FilterQuery, ListSnapshotsQuery,
    SnapshotDiffQuery, SnapshotMetadata,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::Response,
};

use crate::handlers::sessions::redacted_json_response;
use std::path::Path as FsPath;

pub async fn list_snapshots(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ListSnapshotsQuery>,
    Query(share): Query<crate::handlers::sharing::ShareTokenQuery>,
) -> ServerResult<Response> {
    // A5: an external `?st=<token>` grant lists a REDACTED view of exactly the
    // GRANTED session's snapshots (the token is bound to a session, so the caller
    // MUST pass that `session_id`; the grant's owning tenant scopes the list, not
    // the caller's). The no-token owner path stays `None` (byte-identical).
    match share.st.as_deref() {
        Some(token) => {
            let session_id = query.session_id.as_deref().ok_or_else(|| {
                ServerError::BadRequest("session_id is required with a share token".to_string())
            })?;
            let (grant_tenant, policy) =
                crate::handlers::sharing::resolve_share_view_policy(&state, session_id, token)
                    .await?;
            list_snapshots_scoped(&grant_tenant, &state, query, policy).await
        }
        None => list_snapshots_scoped(&tenant_ctx, &state, query, RedactionPolicy::None).await,
    }
}

/// Redaction milestone **S2**: policy-aware `list_snapshots` builder. The public
/// handler passes [`RedactionPolicy::None`] (behavior unchanged this stage); a
/// later stage wires an external viewer scope to a redacting policy so snapshot
/// labels are scrubbed. See [`redacted_json_response`].
async fn list_snapshots_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    query: ListSnapshotsQuery,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    if let Some(workspace_path) = query.workspace_path.as_deref() {
        // The filter canonicalizes the path on THIS server, which answers
        // whether a tenant-named server directory exists.
        crate::hosted_placement::refuse_server_filesystem(
            &state.config,
            "Filtering snapshots by workspace path",
        )?;
        validate_workspace_path(workspace_path, &state.config.execution)
            .map_err(|err| ServerError::BadRequest(format!("Invalid workspace path: {}", err)))?;
    }

    let mut response = state.agentharborfs_snapshots.list_snapshots_for_tenant(
        &query,
        &tenant_id_string(tenant_ctx),
        allow_unscoped_agentharborfs(state),
    )?;
    if crate::hosted_workspace::served_by_executors(state) {
        // A hosted session's snapshots are held by its executor: listed from
        // their registry entries, as the session's timeline is.
        response.snapshots.extend(
            crate::handlers::sessions::list_executor_held_snapshots(
                state,
                tenant_ctx,
                query.session_id.as_deref(),
                query.branch_id.as_deref(),
            )
            .await?,
        );
        response.snapshots.sort_by_key(|snapshot| snapshot.created_at);
    }
    Ok(redacted_json_response(response, policy))
}

pub async fn create_snapshot(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(team_ctx): axum::Extension<TeamContext>,
    axum::Extension(principal): axum::Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(request): Json<CreateSnapshotRequest>,
) -> ServerResult<(StatusCode, Json<SnapshotMetadata>)> {
    if team_ctx.tenant() != &tenant_ctx {
        return Err(ServerError::Internal(
            "TenantContext and TeamContext disagree during snapshot authorization".to_string(),
        ));
    }
    if request.workspace_path.is_none() && crate::hosted_workspace::served_by_executors(&state) {
        // The `sessionId` form snapshots the SESSION's workspace, which in a
        // hosted deployment is on its executor: the snapshot is taken there
        // and the server records only its registry entry.
        let session_id = request.session_id.as_deref().ok_or_else(|| {
            ServerError::BadRequest("either workspacePath or sessionId is required".to_string())
        })?;
        authorize_snapshot_session(
            &state,
            &team_ctx,
            principal.can_access_org_level_resources(),
            session_id,
        )
        .await?;
        if request.branch_id.is_some() {
            return Err(ServerError::BadRequest(
                "a hosted session's snapshot names no branch: its branches are on its executor"
                    .to_string(),
            ));
        }
        let snapshot = crate::handlers::sessions::create_hosted_session_snapshot(
            &state,
            &tenant_ctx,
            session_id,
            request.name,
        )
        .await?;
        return Ok((StatusCode::CREATED, Json(snapshot)));
    }
    let workspace_path = resolve_snapshot_workspace(
        &state,
        &team_ctx,
        principal.can_access_org_level_resources(),
        &request,
    )
    .await?;
    if let Some(branch_id) = request.branch_id.as_deref() {
        require_agentharborfs_branch_reference_access(&state, &tenant_ctx, branch_id)?;
    }
    // A hosted deployment took the `sessionId` form above, on the session's
    // executor. (The `workspacePath` form is admitted only for a workspace the
    // tenant registered; see `require_tenant_snapshot_workspace`.)
    let snapshot = state.agentharborfs_snapshots.create_snapshot(CreateAgentHarborFsSnapshot {
        workspace_path,
        session_id: request.session_id,
        branch_id: request.branch_id,
        name: request.name,
        org_id: Some(tenant_id_string(&tenant_ctx)),
    })?;

    Ok((StatusCode::CREATED, Json(snapshot)))
}

pub async fn get_snapshot(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(share): Query<crate::handlers::sharing::ShareTokenQuery>,
) -> ServerResult<Response> {
    // A5: an external `?st=<token>` grant reads a REDACTED snapshot, but only
    // when the snapshot belongs to the token's GRANTED session (resolved from the
    // snapshot's own `session_id`), so a per-session grant cannot fan out to the
    // tenant's other snapshots. The no-token owner path stays `None`.
    match share.st.as_deref() {
        Some(token) => {
            let (grant_tenant, policy) =
                crate::handlers::sharing::resolve_snapshot_share_scope(&state, &[&id], token)
                    .await?;
            get_snapshot_scoped(&grant_tenant, &state, id, policy).await
        }
        None => get_snapshot_scoped(&tenant_ctx, &state, id, RedactionPolicy::None).await,
    }
}

/// Redaction milestone **S2**: policy-aware `get_snapshot` builder. The public
/// handler passes [`RedactionPolicy::None`]. See [`redacted_json_response`].
async fn get_snapshot_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    id: String,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    if crate::hosted_workspace::served_by_executors(state) {
        if let Some((_, snapshot)) =
            crate::handlers::sessions::executor_held_snapshot(state, tenant_ctx, &id).await?
        {
            return Ok(redacted_json_response(snapshot, policy));
        }
    }
    require_agentharborfs_snapshot_access(state, tenant_ctx, &id)?;
    Ok(redacted_json_response(
        state.agentharborfs_snapshots.get_snapshot(&id)?,
        policy,
    ))
}

pub async fn delete_snapshot(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<DeleteSnapshotResponse>> {
    if crate::hosted_workspace::served_by_executors(&state) {
        if let Some(deleted) =
            crate::handlers::sessions::delete_executor_held_snapshot(&state, &tenant_ctx, &id)
                .await?
        {
            return Ok(Json(deleted));
        }
    }
    require_agentharborfs_snapshot_access(&state, &tenant_ctx, &id)?;
    Ok(Json(state.agentharborfs_snapshots.delete_snapshot(&id)?))
}

pub async fn diff_snapshots(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<SnapshotDiffQuery>,
    Query(share): Query<crate::handlers::sharing::ShareTokenQuery>,
) -> ServerResult<Response> {
    // A5: external `?st=` diffs REDACTED, and only when BOTH snapshots belong to
    // the token's granted session. The no-token owner path stays `None`.
    match share.st.as_deref() {
        Some(token) => {
            let (grant_tenant, policy) = crate::handlers::sharing::resolve_snapshot_share_scope(
                &state,
                &[&id, &query.against],
                token,
            )
            .await?;
            diff_snapshots_scoped(&grant_tenant, &state, id, query, policy).await
        }
        None => diff_snapshots_scoped(&tenant_ctx, &state, id, query, RedactionPolicy::None).await,
    }
}

/// Redaction milestone **S2**: policy-aware `diff_snapshots` builder. The public
/// handler passes [`RedactionPolicy::None`] (behavior unchanged this stage); a
/// later stage wires an external viewer scope to a redacting policy so the diff
/// content is scrubbed. See [`redacted_json_response`].
async fn diff_snapshots_scoped(
    tenant_ctx: &TenantContext,
    state: &AppState,
    id: String,
    query: SnapshotDiffQuery,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    if crate::hosted_workspace::served_by_executors(state) {
        if let Some(diff) = crate::handlers::sessions::diff_executor_held_snapshots(
            state,
            tenant_ctx,
            &id,
            &query.against,
        )
        .await?
        {
            return Ok(redacted_json_response(diff, policy));
        }
    }
    require_agentharborfs_snapshot_access(state, tenant_ctx, &id)?;
    require_agentharborfs_snapshot_access(state, tenant_ctx, &query.against)?;
    Ok(redacted_json_response(
        state.agentharborfs_snapshots.diff_snapshots(&id, &query.against)?,
        policy,
    ))
}

pub async fn reject_snapshot_mutation(
    Path((id, path)): Path<(String, String)>,
) -> ServerResult<()> {
    Err(ServerError::Forbidden(format!(
        "snapshot '{}' path '{}' is immutable; mutate a branch head instead",
        id, path
    )))
}

async fn resolve_snapshot_workspace(
    state: &AppState,
    team_ctx: &TeamContext,
    include_org_level: bool,
    request: &CreateSnapshotRequest,
) -> ServerResult<String> {
    let (workspace_path, raw_workspace_path) =
        if let Some(workspace_path) = request.workspace_path.clone() {
            (workspace_path, true)
        } else if let Some(session_id) = request.session_id.as_deref() {
            let session =
                authorize_snapshot_session(state, team_ctx, include_org_level, session_id).await?;
            (
                crate::local_workspace::local_mount_path(&session.session).to_string(),
                false,
            )
        } else {
            return Err(ServerError::BadRequest(
                "either workspacePath or sessionId is required".to_string(),
            ));
        };

    validate_workspace_path(&workspace_path, &state.config.execution)
        .map_err(|err| ServerError::BadRequest(format!("Invalid workspace path: {}", err)))?;
    if raw_workspace_path {
        require_tenant_snapshot_workspace(state, team_ctx, include_org_level, &workspace_path)
            .await?;
    }
    Ok(workspace_path)
}

/// The session a `sessionId` snapshot names, if the caller may address it:
/// the session's organization, and its team (or organization authority for an
/// organization-level session).
async fn authorize_snapshot_session(
    state: &AppState,
    team_ctx: &TeamContext,
    include_org_level: bool,
    session_id: &str,
) -> ServerResult<crate::models::InternalSession> {
    let tenant_ctx = team_ctx.tenant();
    let scope = state
        .session_store
        .session_team_scope_for_tenant(
            session_id,
            &tenant_id_string(tenant_ctx),
            allow_unscoped_agentharborfs(state),
        )
        .await
        .map_err(|error| {
            ServerError::Internal(format!(
                "Failed to authorize snapshot session workspace: {error}"
            ))
        })?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()))?;
    if !request_can_access_team_scope(team_ctx, include_org_level, scope.as_deref()) {
        return Err(ServerError::SessionNotFound(session_id.to_string()));
    }
    let Some(session) = state
        .session_store
        .get_session_for_tenant(
            session_id,
            &tenant_id_string(tenant_ctx),
            allow_unscoped_agentharborfs(state),
        )
        .await?
    else {
        return Err(ServerError::SessionNotFound(session_id.to_string()));
    };
    Ok(session)
}

fn paths_match(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }

    let left = FsPath::new(left);
    let right = FsPath::new(right);
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

async fn tenant_owns_snapshot_workspace(
    state: &AppState,
    team_ctx: &TeamContext,
    include_org_level: bool,
    workspace_path: &str,
) -> ServerResult<bool> {
    if matches!(state.config.deployment_mode, DeploymentMode::SingleUser) {
        return Ok(true);
    }

    let tenant_ctx = team_ctx.tenant();
    if !crate::hosted_placement::local_execution_allowed(&state.config) {
        // A hosted session's workspace path names a directory on its
        // organization's executor, never one on this server: a session never
        // lets a tenant snapshot a server path. Only a registered repository
        // root does (below).
        return tenant_owns_repository_root(state, team_ctx, include_org_level, workspace_path)
            .await;
    }
    let org_id = tenant_id_string(tenant_ctx);
    let sessions = state
        .session_store
        .list_sessions_for_team(
            &FilterQuery {
                status: None,
                agent: None,
                project_id: None,
                org_id: None,
                task_id: None,
                ..FilterQuery::default()
            },
            &org_id,
            team_ctx.team().map(|team| team.as_str()),
            false,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list tenant sessions: {e}")))?;
    for session in sessions.iter().filter(|session| {
        paths_match(
            crate::local_workspace::local_mount_path(session),
            workspace_path,
        )
    }) {
        let scope = state
            .session_store
            .session_team_scope_for_tenant(&session.id, &org_id, false)
            .await
            .map_err(|error| {
                ServerError::Internal(format!(
                    "Failed to authorize tenant session workspace: {error}"
                ))
            })?;
        if scope.as_ref().is_some_and(|owning_team| {
            request_can_access_team_scope(team_ctx, include_org_level, owning_team.as_deref())
        }) {
            return Ok(true);
        }
    }

    let db_session_store = DbSessionStore::for_database(state.db.as_ref(), tenant_ctx)
        .with_team(team_ctx.team().cloned());
    let db_sessions = db_session_store
        .list()
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list tenant session rows: {e}")))?;
    for session in db_sessions.iter().filter(|session| {
        session
            .workspace_path
            .as_deref()
            .is_some_and(|path| paths_match(path, workspace_path))
    }) {
        let scope = db_session_store.team_scope(&session.id).await.map_err(|error| {
            ServerError::Internal(format!(
                "Failed to authorize persisted tenant session workspace: {error}"
            ))
        })?;
        if scope.as_ref().is_some_and(|owning_team| {
            request_can_access_team_scope(team_ctx, include_org_level, owning_team.as_deref())
        }) {
            return Ok(true);
        }
    }

    tenant_owns_repository_root(state, team_ctx, include_org_level, workspace_path).await
}

/// Whether `workspace_path` is the root of a repository registered to the
/// caller's organization (and team scope).
async fn tenant_owns_repository_root(
    state: &AppState,
    team_ctx: &TeamContext,
    include_org_level: bool,
    workspace_path: &str,
) -> ServerResult<bool> {
    let tenant_ctx = team_ctx.tenant();
    let repo_store = RepoStore::for_database(state.db.as_ref(), tenant_ctx)
        .with_team(team_ctx.team().cloned())
        .with_org_level_access(include_org_level);
    let repos = repo_store
        .list()
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list tenant repositories: {e}")))?;
    Ok(repos
        .iter()
        .filter_map(|repo| repo.root_path.as_deref())
        .any(|root_path| paths_match(root_path, workspace_path)))
}

async fn require_tenant_snapshot_workspace(
    state: &AppState,
    team_ctx: &TeamContext,
    include_org_level: bool,
    workspace_path: &str,
) -> ServerResult<()> {
    if tenant_owns_snapshot_workspace(state, team_ctx, include_org_level, workspace_path).await? {
        Ok(())
    } else {
        Err(ServerError::NotFound("Workspace not found".to_string()))
    }
}
