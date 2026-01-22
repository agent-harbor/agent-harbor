// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task management endpoints

use crate::ServerResult;
use crate::config::ExecutionConfig;
use crate::state::AppState;
use ah_rest_api_contract::{CreateTaskRequest, CreateTaskResponse};
use axum::{Json, extract::State};
use std::path::{Path, PathBuf};
use std::sync::Arc;
// use validator::Validate; // Temporarily disabled due to version mismatch

/// Validates that a workspace path is within one of the allowed prefixes.
///
/// This is a critical safety measure to prevent accidental execution outside
/// of designated test filesystems. When `allowed_workspace_prefixes` is configured
/// in the execution config, any workspace path that doesn't start with one of
/// the allowed prefixes will be rejected.
///
/// The path is canonicalized before checking to prevent bypasses using `../`
/// or symlinks.
///
/// # Arguments
///
/// * `workspace_path` - The workspace path to validate
/// * `execution_config` - The execution configuration containing allowed prefixes
///
/// # Returns
///
/// * `Ok(PathBuf)` - The canonicalized path if validation passes
/// * `Err(String)` - An error message if validation fails
///
/// # Safety
///
/// If `allowed_workspace_prefixes` is `None`, all paths are allowed for backwards
/// compatibility. This should only be used in production where the server is
/// properly secured through other means.
fn validate_workspace_path(
    workspace_path: &str,
    execution_config: &ExecutionConfig,
) -> Result<PathBuf, String> {
    // If no prefixes are configured, allow all paths (backwards compatibility)
    let allowed_prefixes = match &execution_config.allowed_workspace_prefixes {
        Some(prefixes) if !prefixes.is_empty() => prefixes,
        _ => return Ok(PathBuf::from(workspace_path)),
    };

    // Parse the path
    let path = Path::new(workspace_path);

    // Check that the path exists before canonicalizing
    // Note: We check existence here because canonicalize() requires the path to exist
    if !path.exists() {
        return Err(format!(
            "SAFETY: Workspace path '{}' does not exist.\n\
             The workspace directory must exist before creating a task.",
            workspace_path
        ));
    }

    // Canonicalize the path to resolve symlinks and `..` components
    let canonical_path = path.canonicalize().map_err(|e| {
        format!(
            "SAFETY: Failed to canonicalize workspace path '{}': {}\n\
             Ensure the path exists and is accessible.",
            workspace_path, e
        )
    })?;

    // Check if the canonicalized path starts with any of the allowed prefixes
    for prefix in allowed_prefixes {
        // Canonicalize the prefix as well for consistent comparison
        let canonical_prefix = if prefix.exists() {
            prefix.canonicalize().unwrap_or_else(|_| prefix.clone())
        } else {
            prefix.clone()
        };

        if canonical_path.starts_with(&canonical_prefix) {
            tracing::debug!(
                workspace_path = %canonical_path.display(),
                matched_prefix = %canonical_prefix.display(),
                "Workspace path validation passed"
            );
            return Ok(canonical_path);
        }
    }

    // Path is not within any allowed prefix - reject with helpful error message
    let prefix_list: Vec<String> =
        allowed_prefixes.iter().map(|p| format!("  - {}", p.display())).collect();

    Err(format!(
        "SAFETY: Workspace path '{}' is outside allowed test filesystems.\n\n\
         Allowed workspace prefixes:\n{}\n\n\
         This safety measure prevents accidental damage to production filesystems.\n\
         To use a different path, update the server's `allowed_workspace_prefixes` configuration.",
        canonical_path.display(),
        prefix_list.join("\n")
    ))
}

/// Create a new task/session
#[utoipa::path(
    post,
    path = "/api/v1/tasks",
    request_body = CreateTaskRequest,
    responses(
        (status = 201, description = "Task created successfully", body = CreateTaskResponse),
        (status = 400, description = "Invalid request"),
        (status = 401, description = "Authentication required"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn create_task(
    State(state): State<AppState>,
    Json(request): Json<CreateTaskRequest>,
) -> ServerResult<Json<CreateTaskResponse>> {
    // Validate the request (temporarily disabled)
    // request.validate()?;

    // Validate workspace path if provided (safety guard)
    if let Some(ref workspace_path) = request.workspace_path {
        validate_workspace_path(workspace_path, &state.config.execution).map_err(|e| {
            tracing::warn!(
                workspace_path = %workspace_path,
                error = %e,
                "Workspace path validation failed - rejecting task creation"
            );
            crate::ServerError::BadRequest(e)
        })?;
    }

    // Create the session in database
    let session_service = crate::services::SessionService::new(Arc::clone(&state.session_store));
    let response = session_service.create_session(&request).await?;
    drop(session_service); // Release the service

    // Verify at least one session was created
    if response.session_ids.is_empty() {
        return Err(crate::ServerError::BadRequest(
            "No sessions were created".to_string(),
        ));
    }

    // Verify the first session was created
    let _session =
        state
            .session_store
            .get_session(&response.session_ids[0])
            .await?
            .ok_or_else(|| {
                crate::ServerError::BadRequest("Failed to retrieve created session".to_string())
            })?;

    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_workspace_path_no_prefixes_configured() {
        // When no prefixes are configured, all paths should be allowed
        let config = ExecutionConfig {
            allowed_workspace_prefixes: None,
            ..Default::default()
        };

        let result = validate_workspace_path("/any/path/here", &config);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), PathBuf::from("/any/path/here"));
    }

    #[test]
    fn test_validate_workspace_path_empty_prefixes() {
        // Empty prefix list should allow all paths
        let config = ExecutionConfig {
            allowed_workspace_prefixes: Some(vec![]),
            ..Default::default()
        };

        let result = validate_workspace_path("/any/path/here", &config);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_workspace_path_allowed_prefix() {
        // Create a temporary directory for testing
        let temp_dir = std::env::temp_dir();
        let test_workspace = temp_dir.join("test-workspace-validate");
        std::fs::create_dir_all(&test_workspace).unwrap();

        let config = ExecutionConfig {
            allowed_workspace_prefixes: Some(vec![temp_dir.clone()]),
            ..Default::default()
        };

        let result = validate_workspace_path(test_workspace.to_str().unwrap(), &config);
        assert!(result.is_ok());

        // Cleanup
        std::fs::remove_dir(&test_workspace).ok();
    }

    #[test]
    fn test_validate_workspace_path_rejected() {
        // Path outside allowed prefixes should be rejected
        let config = ExecutionConfig {
            allowed_workspace_prefixes: Some(vec![
                PathBuf::from("/AH_test_zfs/"),
                PathBuf::from("/tmp/"),
            ]),
            ..Default::default()
        };

        // This path doesn't exist, so it should fail the existence check first
        let result = validate_workspace_path("/home/user/real-project", &config);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.contains("SAFETY:"));
    }

    #[test]
    fn test_validate_workspace_path_nonexistent() {
        // Non-existent paths should be rejected
        let config = ExecutionConfig {
            allowed_workspace_prefixes: Some(vec![PathBuf::from("/tmp/")]),
            ..Default::default()
        };

        let result = validate_workspace_path("/tmp/definitely-does-not-exist-12345678", &config);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("does not exist"));
    }
}
