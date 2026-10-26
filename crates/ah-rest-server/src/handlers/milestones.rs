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
use std::path::{Path as FilePath, PathBuf};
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
    let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
    let task_id_typed = ah_local_db::TaskId(task_id.clone());
    let task = task_store
        .get(&task_id_typed)
        .await
        .map_err(|e| ServerError::Internal(format!("Failed to look up task: {e}")))?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;
    // The walk reads the task's workspace. A hosted task's workspace is on its
    // executor, which runs the same walk there (`workspace_milestone_progress`).
    if crate::hosted_workspace::served_by_executors(&state) {
        let workspace =
            crate::hosted_workspace::HostedWorkspace::for_task(&state, &tenant_ctx, &task).await?;
        let progress: MilestoneProgressResponse = workspace
            .inspect(
                ah_executor_control_proto::WorkspaceInspection::TaskMilestones {
                    task_id: task_id.clone(),
                    prompt: task.prompt.clone(),
                },
            )
            .await?;
        return Ok(Json(progress));
    }

    let workspace_path = task.workspace_path.ok_or_else(|| {
        ServerError::BadRequest(format!("Task {task_id} has no workspace path configured"))
    })?;

    Ok(Json(
        workspace_milestone_progress(&task_id, &workspace_path, &task.prompt).await?,
    ))
}

/// The milestone progress of the workspace at `workspace_path`: steps 2–5 of
/// [`get_task_milestones`], against a workspace on this machine.
///
/// A local server runs it on its own workspace; a hosted executor runs it on
/// the task's workspace on its disk
/// ([`ah_executor_control_proto::WorkspaceInspection::TaskMilestones`]), so the
/// hosted server never walks a tenant-chosen path of its own.
pub async fn workspace_milestone_progress(
    task_id: &str,
    workspace_path: &str,
    prompt: &str,
) -> ServerResult<MilestoneProgressResponse> {
    let task_id = task_id.to_string();
    // 2. Find all .milestones.org files in the workspace
    let workspace_dir = FilePath::new(&workspace_path);
    if !workspace_dir.is_dir() {
        return Err(ServerError::BadRequest(format!(
            "Workspace path '{}' does not exist or is not a directory",
            workspace_path
        )));
    }

    let discovered_milestone_files = discover_milestone_files(workspace_dir)?;
    let milestone_files =
        filter_milestone_files_for_prompt(workspace_dir, &discovered_milestone_files, prompt);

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
        discovered_file_count = discovered_milestone_files.len(),
        "Parsed milestone files"
    );

    // 4. Pending feedback: feedback endpoints are currently stubs, return empty
    let pending_feedback = Vec::new();

    // 5. Return structured response
    Ok(MilestoneProgressResponse {
        task_id,
        files,
        pending_feedback,
    })
}

/// Recursively discover `.milestones.org` files in a workspace directory.
fn discover_milestone_files(workspace_dir: &FilePath) -> Result<Vec<PathBuf>, ServerError> {
    let mut result = Vec::new();
    discover_milestone_files_recursive(workspace_dir, &mut result, 0)?;
    result.sort();
    Ok(result)
}

fn discover_milestone_files_recursive(
    dir: &FilePath,
    result: &mut Vec<PathBuf>,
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

        // Skip hidden, dependency, and build-output directories. The WebUI
        // promotes this endpoint as task progress; walking generated package
        // trees such as node_modules makes unrelated dependency milestones look
        // like progress for the current task and can make the page slow.
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if should_skip_milestone_walk_dir(name) {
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

fn filter_milestone_files_for_prompt(
    workspace_dir: &FilePath,
    discovered_files: &[PathBuf],
    prompt: &str,
) -> Vec<PathBuf> {
    let hints = milestone_path_hints_from_prompt(prompt);
    if hints.is_empty() {
        return discovered_files
            .iter()
            .filter(|path| milestone_file_is_top_level(workspace_dir, path))
            .cloned()
            .collect();
    }

    discovered_files
        .iter()
        .filter(|path| {
            hints.iter().any(|hint| milestone_file_matches_hint(workspace_dir, path, hint))
        })
        .cloned()
        .collect()
}

fn milestone_file_is_top_level(workspace_dir: &FilePath, file_path: &FilePath) -> bool {
    let Ok(relative_file) = file_path.strip_prefix(workspace_dir) else {
        return false;
    };
    relative_file.parent().is_none_or(|parent| parent.as_os_str().is_empty())
}

fn milestone_path_hints_from_prompt(prompt: &str) -> Vec<String> {
    let mut hints = Vec::new();
    for token in prompt.split(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                '`' | '\'' | '"' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';'
            )
    }) {
        let Some(index) = token.find(".milestones.org") else {
            continue;
        };
        let end = index + ".milestones.org".len();
        let hint = token[..end].trim_matches(|ch| matches!(ch, ':' | '.' | '!' | '?'));
        if !hint.is_empty() && !hints.iter().any(|existing| existing == hint) {
            hints.push(hint.to_string());
        }
    }
    hints
}

fn milestone_file_matches_hint(workspace_dir: &FilePath, file_path: &FilePath, hint: &str) -> bool {
    let hint_path = FilePath::new(hint);

    if hint_path.is_absolute() {
        return same_normalized_path(file_path, hint_path)
            || hint_path.strip_prefix(workspace_dir).ok().is_some_and(|relative_hint| {
                relative_hint_matches(workspace_dir, file_path, relative_hint)
            });
    }

    relative_hint_matches(workspace_dir, file_path, hint_path)
}

fn relative_hint_matches(
    workspace_dir: &FilePath,
    file_path: &FilePath,
    relative_hint: &FilePath,
) -> bool {
    let Ok(relative_file) = file_path.strip_prefix(workspace_dir) else {
        return false;
    };

    let normalized_file = normalize_path_for_match(relative_file);
    let normalized_hint = normalize_path_for_match(relative_hint);
    if normalized_file == normalized_hint {
        return true;
    }

    !normalized_hint.contains('/')
        && file_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == normalized_hint)
}

fn same_normalized_path(left: &FilePath, right: &FilePath) -> bool {
    normalize_path_for_match(left) == normalize_path_for_match(right)
}

fn normalize_path_for_match(path: &FilePath) -> String {
    path.to_string_lossy().replace('\\', "/").trim_start_matches("./").to_string()
}

fn should_skip_milestone_walk_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "node_modules"
                | "target"
                | "test-runs"
                | "recordings"
                | "artifacts"
                | "dist"
                | "build"
                | ".next"
                | ".nuxt"
                | ".vite"
                | ".turbo"
        )
}

#[cfg(test)]
mod tests {
    use super::{
        discover_milestone_files, filter_milestone_files_for_prompt,
        milestone_path_hints_from_prompt,
    };
    use std::fs;
    use std::path::Path;

    fn write_milestone_file(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create milestone parent");
        }
        fs::write(
            path,
            "#+TITLE: Test Milestones\n* Milestones\n** M0: Setup\n   :PROPERTIES:\n   :status: planned\n   :END:\n",
        )
        .expect("write milestone file");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn discover_milestone_files_skips_dependency_and_build_dirs() {
        let tmp = tempfile::tempdir().expect("create temp workspace");
        write_milestone_file(&tmp.path().join("specs/Feature.milestones.org"));
        write_milestone_file(
            &tmp.path()
                .join("node_modules/@agent-harbor/platform/specs/Dependency.milestones.org"),
        );
        write_milestone_file(&tmp.path().join("target/debug/Generated.milestones.org"));
        write_milestone_file(
            &tmp.path().join("test-runs/run-1/workspace/Generated.milestones.org"),
        );
        write_milestone_file(&tmp.path().join(".ah/Hidden.milestones.org"));

        let files = discover_milestone_files(tmp.path()).expect("discover milestone files");
        let relative: Vec<String> = files
            .iter()
            .map(|path| {
                path.strip_prefix(tmp.path())
                    .expect("path under temp workspace")
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();

        assert_eq!(relative, vec!["specs/Feature.milestones.org"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn milestone_path_hints_from_prompt_extracts_referenced_files() {
        let hints = milestone_path_hints_from_prompt(
            "Read `/repo/specs/Feature.milestones.org` and also \
             specs/Other.milestones.org.",
        );

        assert_eq!(
            hints,
            vec![
                "/repo/specs/Feature.milestones.org",
                "specs/Other.milestones.org"
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn filter_milestone_files_for_prompt_allows_top_level_files_without_explicit_reference() {
        let tmp = tempfile::tempdir().expect("create temp workspace");
        let feature = tmp.path().join("Feature.milestones.org");
        let unrelated = tmp.path().join("Unrelated.milestones.org");
        write_milestone_file(&feature);
        write_milestone_file(&unrelated);
        let discovered = discover_milestone_files(tmp.path()).expect("discover milestone files");

        let filtered =
            filter_milestone_files_for_prompt(tmp.path(), &discovered, "Run a dogfood campaign");

        assert_eq!(filtered, vec![feature, unrelated]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn filter_milestone_files_for_prompt_hides_nested_catalog_without_explicit_reference() {
        let tmp = tempfile::tempdir().expect("create temp workspace");
        let feature = tmp.path().join("specs/Feature.milestones.org");
        let unrelated = tmp.path().join("platform/specs/Unrelated.milestones.org");
        write_milestone_file(&feature);
        write_milestone_file(&unrelated);
        let discovered = discover_milestone_files(tmp.path()).expect("discover milestone files");

        let filtered =
            filter_milestone_files_for_prompt(tmp.path(), &discovered, "Run a dogfood campaign");

        assert!(filtered.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn filter_milestone_files_for_prompt_selects_referenced_file_only() {
        let tmp = tempfile::tempdir().expect("create temp workspace");
        let feature = tmp.path().join("specs/Feature.milestones.org");
        let unrelated = tmp.path().join("specs/Unrelated.milestones.org");
        write_milestone_file(&feature);
        write_milestone_file(&unrelated);
        let discovered = discover_milestone_files(tmp.path()).expect("discover milestone files");
        let prompt = format!(
            "Read the milestone file at `{}` and implement it.",
            feature.display()
        );

        let filtered = filter_milestone_files_for_prompt(tmp.path(), &discovered, &prompt);

        assert_eq!(filtered, vec![feature]);
    }
}
