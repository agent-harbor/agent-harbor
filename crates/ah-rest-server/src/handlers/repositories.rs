// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository-related handlers

use crate::error::{ServerError, ServerResult};
use crate::services::RepositoryService;
use crate::state::AppState;
use ah_rest_api_contract::{
    AutocompleteQuery, AutocompleteResponse, BranchInfo, RepositoryBranchesResponse,
    RepositoryFile, RepositoryFilesResponse,
};
use axum::{Json, extract::Path, extract::Query, extract::State};

/// Get branches for a repository
#[utoipa::path(
    get,
    path = "/api/v1/repositories/{id}/branches",
    responses(
        (status = 200, description = "List of branches for the repository", body = RepositoryBranchesResponse),
        (status = 404, description = "Repository not found"),
        (status = 500, description = "Internal server error")
    ),
    params(
        ("id" = String, Path, description = "Repository ID")
    )
)]
pub async fn get_repository_branches(
    State(state): State<AppState>,
    Path(repository_id): Path<String>,
) -> ServerResult<Json<RepositoryBranchesResponse>> {
    let repository_service = RepositoryService::new(state.db.clone());

    let branches =
        repository_service.get_repository_branches(&repository_id).await.map_err(|e| {
            tracing::error!(
                "Failed to get branches for repository {}: {}",
                repository_id,
                e
            );
            ServerError::Internal("Failed to get repository branches".to_string())
        })?;

    let response = RepositoryBranchesResponse {
        repository_id: repository_id.clone(),
        branches: branches
            .into_iter()
            .map(|branch| BranchInfo {
                name: branch.name,
                is_default: branch.is_default,
                last_commit: branch.last_commit,
            })
            .collect(),
    };

    Ok(Json(response))
}

/// Get files for a repository
#[utoipa::path(
    get,
    path = "/api/v1/repositories/{id}/files",
    responses(
        (status = 200, description = "List of files for the repository", body = RepositoryFilesResponse),
        (status = 404, description = "Repository not found"),
        (status = 500, description = "Internal server error")
    ),
    params(
        ("id" = String, Path, description = "Repository ID")
    )
)]
pub async fn get_repository_files(
    State(state): State<AppState>,
    Path(repository_id): Path<String>,
) -> ServerResult<Json<RepositoryFilesResponse>> {
    let repository_service = RepositoryService::new(state.db.clone());

    let files = repository_service.get_repository_files(&repository_id).await.map_err(|e| {
        tracing::error!(
            "Failed to get files for repository {}: {}",
            repository_id,
            e
        );
        ServerError::Internal("Failed to get repository files".to_string())
    })?;

    let response = RepositoryFilesResponse {
        repository_id: repository_id.clone(),
        files: files
            .into_iter()
            .map(|file| RepositoryFile {
                path: file.path,
                detail: file.detail,
            })
            .collect(),
    };

    Ok(Json(response))
}

/// Unified autocomplete for files, workflows, and workspace terms.
///
/// Returns matching results for the requested `types` parameter.
///
/// Security note: `paths` and `commands` are **intentionally not implemented**
/// in the REST service context because they would allow authenticated clients
/// to enumerate the server's host filesystem and `$PATH`. Those completion
/// modes are only safe in local, single-user mode (handled by the TUI local
/// backend).
#[utoipa::path(
    get,
    path = "/api/v1/repositories/{id}/autocomplete",
    responses(
        (status = 200, description = "Autocomplete results", body = AutocompleteResponse),
        (status = 404, description = "Repository not found"),
        (status = 500, description = "Internal server error")
    ),
    params(
        ("id" = String, Path, description = "Repository ID"),
        ("q" = Option<String>, Query, description = "Search query (partial path, name, command, or term)"),
        ("types" = Option<String>, Query, description = "Comma-separated types: files, workflows, workspace-terms (default: files,workflows). Note: `paths` and `commands` are disabled in REST server mode for security."),
        ("limit" = Option<u32>, Query, description = "Maximum results per type (default: 10, max: 50)"),
        ("include_hidden" = Option<bool>, Query, description = "Include hidden files/directories (default: false for paths, true for files)"),
        ("current_path" = Option<String>, Query, description = "Current directory path for resolving relative paths (used with paths type)")
    )
)]
pub async fn autocomplete(
    State(state): State<AppState>,
    Path(repository_id): Path<String>,
    Query(query): Query<AutocompleteQuery>,
) -> ServerResult<Json<AutocompleteResponse>> {
    let repository_service = RepositoryService::new(state.db.clone());

    let limit = query.limit.unwrap_or(10).min(50);
    let query_str = query.q.as_deref();

    // Parse the types parameter — each value maps to a distinct completion context.
    let types_str = query.types.as_deref().unwrap_or("files,workflows");
    let include_files = types_str.contains("files");
    let include_workflows = types_str.contains("workflows");
    let include_workspace_terms = types_str.contains("workspace-terms");
    let include_paths = types_str.contains("paths");
    let include_commands = types_str.contains("commands");

    let response = repository_service
        .autocomplete(
            &repository_id,
            query_str,
            include_files,
            include_workflows,
            include_workspace_terms,
            include_paths,
            include_commands,
            query.include_hidden,
            query.current_path.as_deref(),
            limit,
        )
        .await
        .map_err(|e| {
            tracing::error!(
                "Failed to get autocomplete for repository {}: {}",
                repository_id,
                e
            );
            ServerError::Internal("Failed to get autocomplete results".to_string())
        })?;

    Ok(Json(response))
}
