// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task Milestone Progress REST API endpoint (M13)
//!
//! Provides structured milestone progress parsed from `.milestones.org` files
//! in a task's workspace. The WebUI uses this for progress bars and milestone
//! detail views.
//!
//! # Endpoint
//!
//! - `GET /api/v1/tasks/{id}/milestones` - Returns parsed progress for all
//!   milestone files in the task's workspace, plus pending feedback.

use crate::error::{ServerError, ServerResult};
use crate::milestone_parser::parse_milestone_file;
use crate::state::AppState;
use ah_local_db::{TaskStore, TenantContext};
use ah_rest_api_contract::MilestoneProgressResponse;
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use std::path::Path as FilePath;
use tracing::debug;

// =============================================================================
// Milestone Progress Endpoint
// =============================================================================

/// Get milestone progress for a task.
///
/// `GET /api/v1/tasks/{id}/milestones`
///
/// Looks up the task to find its workspace path, discovers all
/// `.milestones.org` files in the workspace, parses each one, and returns
/// structured progress data suitable for the WebUI.
pub async fn get_task_milestones(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<MilestoneProgressResponse>> {
    debug!(task_id = %task_id, "Fetching milestone progress");

    // 1. Look up the task to get its workspace_path
    let task_store = TaskStore::new(state.db.pool(), &tenant_ctx);
    let task_id_typed = ah_local_db::TaskId(task_id.clone());
    let task = task_store
        .get(&task_id_typed)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    let workspace_path = task.workspace_path.ok_or_else(|| {
        ServerError::BadRequest(format!("Task {task_id} has no workspace path configured"))
    })?;

    // 2. Find all .milestones.org files in the workspace
    let workspace_dir = FilePath::new(&workspace_path);
    if !workspace_dir.is_dir() {
        return Err(ServerError::BadRequest(format!(
            "Workspace path '{}' does not exist or is not a directory",
            workspace_path
        )));
    }

    let milestone_files = discover_milestone_files(workspace_dir)?;

    // 3. Parse each file
    let mut files = Vec::with_capacity(milestone_files.len());
    for file_path in &milestone_files {
        let content = tokio::fs::read_to_string(file_path).await.map_err(|e| {
            ServerError::Internal(format!(
                "Failed to read milestone file '{}': {e}",
                file_path.display()
            ))
        })?;

        // Compute relative path from workspace root
        let relative_path = file_path
            .strip_prefix(workspace_dir)
            .unwrap_or(file_path)
            .to_string_lossy()
            .to_string();

        let parsed = parse_milestone_file(&relative_path, &content);
        files.push(parsed);
    }

    debug!(
        task_id = %task_id,
        file_count = files.len(),
        "Parsed milestone files"
    );

    // 4. Pending feedback: feedback endpoints are currently stubs, return empty
    let pending_feedback = Vec::new();

    // 5. Return structured response
    Ok(Json(MilestoneProgressResponse {
        task_id,
        files,
        pending_feedback,
    }))
}

/// Recursively discover `.milestones.org` files in a workspace directory.
fn discover_milestone_files(
    workspace_dir: &FilePath,
) -> Result<Vec<std::path::PathBuf>, ServerError> {
    let mut result = Vec::new();
    discover_milestone_files_recursive(workspace_dir, &mut result, 0)?;
    result.sort();
    Ok(result)
}

fn discover_milestone_files_recursive(
    dir: &FilePath,
    result: &mut Vec<std::path::PathBuf>,
    depth: usize,
) -> Result<(), ServerError> {
    // Limit recursion depth to avoid runaway traversal
    if depth > 10 {
        return Ok(());
    }

    let entries = std::fs::read_dir(dir).map_err(|e| {
        ServerError::Internal(format!("Failed to read directory '{}': {e}", dir.display()))
    })?;

    for entry in entries {
        let entry = entry
            .map_err(|e| ServerError::Internal(format!("Failed to read directory entry: {e}")))?;
        let path = entry.path();

        // Skip hidden directories (e.g., .git, .ah)
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with('.') {
                continue;
            }
        }

        if path.is_dir() {
            discover_milestone_files_recursive(&path, result, depth + 1)?;
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.ends_with(".milestones.org") {
                result.push(path);
            }
        }
    }

    Ok(())
}
