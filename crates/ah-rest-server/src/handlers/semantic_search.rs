// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Semantic search REST API endpoints.
//!
//! Provides endpoints for querying the workspace's semantic index
//! (hybrid BM25 + vector search over project documentation).
//!
//! # Endpoints
//!
//! - `POST /api/v1/semantic-search` - Query the workspace's semantic index.
//! - `GET /api/v1/semantic-search/status` - Check if a workspace's index exists.

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, request_can_access_team_scope};
use crate::state::AppState;
use ah_local_db::{RepoStore, SessionStore as DbSessionStore, TeamContext};
use ah_rest_api_contract::FilterQuery;
use ah_semantic_index::{
    DocType, KeywordOnly, QueryOptions, RankedResult, VectorCoverage, workspace_index,
};
use axum::{
    Extension, Json,
    extract::{Query, State},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tracing::debug;

// =============================================================================
// Request / Response Types
// =============================================================================

#[derive(Deserialize)]
pub struct SemanticSearchRequest {
    pub workspace_path: String,
    pub query: String,
    pub doc_types: Option<Vec<String>>,
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub struct SemanticSearchResponse {
    pub results: Vec<RankedResult>,
    pub query: String,
    pub document_count: usize,
    /// Why the search ranked by keywords alone, when it did (SI-AREQ1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword_only: Option<KeywordOnly>,
    /// The vectors of the configured model, when there is a provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vectors: Option<VectorCoverage>,
}

#[derive(Deserialize)]
pub struct SemanticSearchStatusQuery {
    pub workspace_path: String,
}

#[derive(Serialize)]
pub struct SemanticSearchStatusResponse {
    pub exists: bool,
    pub document_count: Option<usize>,
    pub db_path: String,
}

// =============================================================================
// Helpers
// =============================================================================

/// Parse a string slice into a [`DocType`], returning `None` for unrecognised
/// values so that unknown filters are silently ignored.
fn parse_doc_type(s: &str) -> Option<DocType> {
    match s.to_lowercase().as_str() {
        "spec" => Some(DocType::Spec),
        "milestone" => Some(DocType::Milestone),
        "code_doc" | "codedoc" => Some(DocType::CodeDoc),
        "dependency_doc" | "dependencydoc" => Some(DocType::DependencyDoc),
        "memory" => Some(DocType::Memory),
        _ => None,
    }
}

fn paths_match(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }

    let left = std::path::Path::new(left);
    let right = std::path::Path::new(right);
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

async fn tenant_owns_workspace_path(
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
        // organization's executor, never one on this server, so a session never
        // lets a tenant open an index at a server path. Only a registered
        // repository root does (below), as for `POST /api/v1/snapshots`.
        return tenant_owns_repository_root(state, team_ctx, include_org_level, workspace_path)
            .await;
    }
    let org_id = tenant_ctx.org_id().as_ref();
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
            org_id,
            team_ctx.team().map(|team| team.as_str()),
            false,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to list tenant sessions: {e}")))?;
    for session in sessions
        .iter()
        .filter(|session| paths_match(&session.workspace.mount_path, workspace_path))
    {
        let scope = state
            .session_store
            .session_team_scope_for_tenant(&session.id, org_id, false)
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

async fn require_tenant_workspace_path(
    state: &AppState,
    team_ctx: &TeamContext,
    include_org_level: bool,
    workspace_path: &str,
) -> ServerResult<()> {
    if tenant_owns_workspace_path(state, team_ctx, include_org_level, workspace_path).await? {
        Ok(())
    } else {
        Err(ServerError::NotFound("Workspace not found".to_string()))
    }
}

// =============================================================================
// Endpoints
// =============================================================================

/// Query the workspace's semantic index.
///
/// POST /api/v1/semantic-search
///
/// Opens `{workspace_path}/.ah/semantic-index.db` and runs a hybrid search.
/// If the index does not exist, returns an empty result set (not an error).
pub async fn search(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(request): Json<SemanticSearchRequest>,
) -> ServerResult<Json<SemanticSearchResponse>> {
    require_tenant_workspace_path(
        &state,
        &team_ctx,
        principal.can_access_org_level_resources(),
        &request.workspace_path,
    )
    .await?;

    let workspace = PathBuf::from(&request.workspace_path);
    let index = workspace_index(&workspace);

    debug!(db = %index.path().display(), query = %request.query, "semantic search");

    // If the index doesn't exist, return empty results.
    let exists = index
        .exists()
        .map_err(|e| ServerError::Internal(format!("Semantic search failed: {e}")))?;
    if !exists {
        return Ok(Json(SemanticSearchResponse {
            results: Vec::new(),
            query: request.query,
            document_count: 0,
            keyword_only: None,
            vectors: None,
        }));
    }

    let doc_types: Option<Vec<DocType>> = request
        .doc_types
        .as_ref()
        .map(|types| types.iter().filter_map(|s| parse_doc_type(s)).collect());

    let options = QueryOptions {
        doc_types,
        limit: request.limit,
        ..Default::default()
    };

    // The index lives in a workspace an agent can write: in the daemon the
    // read runs in the foreign-database helper (`query_index`, SDS3).
    let answer = ah_semantic_index::query_index(ah_semantic_index::IndexQueryRequest {
        workspace,
        query: Some(request.query.clone()),
        options,
        embedding: state.config.semantic_index_embedding.clone(),
    })
    .await
    .map_err(|e| ServerError::Internal(format!("Semantic search failed: {e}")))?;
    let results = answer.results;
    let document_count = answer.document_count;

    debug!(
        hits = results.len(),
        document_count, "semantic search completed"
    );

    Ok(Json(SemanticSearchResponse {
        results,
        query: request.query,
        document_count,
        keyword_only: answer.keyword_only,
        vectors: answer.vectors,
    }))
}

/// Check whether a workspace's semantic index exists.
///
/// GET /api/v1/semantic-search/status?workspace_path=...
pub async fn status(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Query(query): Query<SemanticSearchStatusQuery>,
) -> ServerResult<Json<SemanticSearchStatusResponse>> {
    require_tenant_workspace_path(
        &state,
        &team_ctx,
        principal.can_access_org_level_resources(),
        &query.workspace_path,
    )
    .await?;

    let workspace = PathBuf::from(&query.workspace_path);
    let index = workspace_index(&workspace);
    let path = index.path();
    // An index that is refused is none that can be searched.
    let exists = index.exists().unwrap_or(false);

    let document_count = if exists {
        ah_semantic_index::query_index(ah_semantic_index::IndexQueryRequest {
            workspace,
            query: None,
            options: QueryOptions::default(),
            embedding: None,
        })
        .await
        .ok()
        .map(|answer| answer.document_count)
    } else {
        None
    };

    debug!(
        db = %path.display(),
        exists,
        document_count,
        "semantic search status"
    );

    Ok(Json(SemanticSearchStatusResponse {
        exists,
        document_count,
        db_path: path.to_string_lossy().into_owned(),
    }))
}
