// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/workspaces/{id}/index`, `…/issues[/{name}]` and
//! `…/areqs[/{areqId}]`: the daemon's in-memory index of the workspace's
//! hosted checkout (`specs/Agentic-Issue-Tracking.md` § The Daemon's In-Memory
//! Index; `specs/REST-Service/API.md` § Workspaces).
//!
//! Any member of the workspace's team may read it; another team's workspace
//! is `404`. The checkout is resolved as the template apply resolves it, so a
//! workspace whose checkout this server does not host is `409`.

use std::path::PathBuf;

use ah_local_db::{TeamContext, TeamPermission, WorkspaceCatalog};
use ah_rest_api_contract::workspace_index::{
    WorkspaceAreqDetail, WorkspaceAreqList, WorkspaceIndexSummary, WorkspaceIssueDetail,
    WorkspaceIssueList,
};
use axum::extract::{Path, State};
use axum::{Extension, Json};

use super::workspace_template_apply::hosted_workspace_root;
use super::workspaces::{CatalogCaller, validate_uid};
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use crate::workspace_index::{WorkspaceIndex, index_for};

/// The hosted checkout of a workspace the caller's team may read.
async fn readable_root(
    state: &AppState,
    team_ctx: &TeamContext,
    principal: &AuthenticatedTenantPrincipal,
    workspace_id: &str,
) -> ServerResult<(String, PathBuf)> {
    validate_uid(workspace_id)?;
    let mut tx = state.db.begin_tenant_tx(team_ctx.org_id().as_str()).await?;
    let caller = CatalogCaller::resolve(tx.as_mut(), team_ctx, principal).await?;
    caller.require(
        TeamPermission::ViewTeam,
        "reading a workspace's issues and AREQs",
    )?;
    let workspace = WorkspaceCatalog::get(tx.as_mut(), &caller.org_id, workspace_id)
        .await?
        .filter(|workspace| caller.owns(workspace))
        .ok_or_else(|| ServerError::NotFound(format!("workspace {workspace_id} not found")))?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    let root = hosted_workspace_root(&state.config, &workspace.uid)?;
    Ok((workspace.uid, root))
}

/// Refresh the root's index and answer from it, off the async runtime.
async fn with_index<T: Send + 'static>(
    root: PathBuf,
    read: impl FnOnce(&WorkspaceIndex) -> T + Send + 'static,
) -> ServerResult<T> {
    tokio::task::spawn_blocking(move || {
        let index = index_for(&root);
        let mut index = index.lock().unwrap_or_else(|e| e.into_inner());
        index.refresh();
        read(&index)
    })
    .await
    .map_err(|error| ServerError::Internal(format!("workspace index task failed: {error}")))
}

/// `GET /api/v1/workspaces/{id}/index`
pub async fn get_workspace_index(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
) -> ServerResult<Json<WorkspaceIndexSummary>> {
    let (uid, root) = readable_root(&state, &team_ctx, &principal, &workspace_id).await?;
    Ok(Json(
        with_index(root, move |index| index.summary(&uid)).await?,
    ))
}

/// `GET /api/v1/workspaces/{id}/issues`
pub async fn list_workspace_issues(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
) -> ServerResult<Json<WorkspaceIssueList>> {
    let (_, root) = readable_root(&state, &team_ctx, &principal, &workspace_id).await?;
    Ok(Json(with_index(root, |index| index.issues()).await?))
}

/// `GET /api/v1/workspaces/{id}/issues/{name}`
pub async fn get_workspace_issue(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path((workspace_id, name)): Path<(String, String)>,
) -> ServerResult<Json<WorkspaceIssueDetail>> {
    let (_, root) = readable_root(&state, &team_ctx, &principal, &workspace_id).await?;
    let wanted = name.clone();
    with_index(root, move |index| index.issue(&wanted))
        .await?
        .map(Json)
        .ok_or_else(|| ServerError::NotFound(format!("no issue {name}")))
}

/// `GET /api/v1/workspaces/{id}/areqs`
pub async fn list_workspace_areqs(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(workspace_id): Path<String>,
) -> ServerResult<Json<WorkspaceAreqList>> {
    let (_, root) = readable_root(&state, &team_ctx, &principal, &workspace_id).await?;
    Ok(Json(with_index(root, |index| index.areqs()).await?))
}

/// `GET /api/v1/workspaces/{id}/areqs/{areqId}`
pub async fn get_workspace_areq(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path((workspace_id, areq_id)): Path<(String, String)>,
) -> ServerResult<Json<WorkspaceAreqDetail>> {
    let (_, root) = readable_root(&state, &team_ctx, &principal, &workspace_id).await?;
    let wanted = areq_id.clone();
    with_index(root, move |index| index.areq(&wanted))
        .await?
        .map(Json)
        .ok_or_else(|| ServerError::NotFound(format!("no AREQ {areq_id}")))
}
