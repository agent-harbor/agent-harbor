// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace management endpoints

use crate::ServerResult;
use crate::error::ServerError;
use ah_core::task_manager_wire::socket_dir;
use ah_core::workspace_prep::{
    CleanupWorkspaceRequestPayload, HostHandle, PrepareWorkspaceRequestPayload, PreparedWorkspace,
    cleanup_workspace_local, prepare_workspace_local,
};
use ah_rest_api_contract::Workspace;
use axum::{Json, extract::Path};
use uuid::Uuid;

/// List workspaces
pub async fn list_workspaces() -> ServerResult<Json<Vec<Workspace>>> {
    // Placeholder - return empty list
    Ok(Json(vec![]))
}

/// Get workspace details
pub async fn get_workspace(Path(_workspace_id): Path<String>) -> ServerResult<Json<Workspace>> {
    // Placeholder - return not found
    Err(ServerError::BadRequest("Workspace not found".to_string()))
}

/// Prepare a writable workspace on this REST server's executor side.
///
/// This is the REST peer of the daemon control-plane `PrepareWorkspace`
/// RPC. The request/response bodies reuse `ah_core::workspace_prep` so
/// the local RPC and remote REST path agree on JSON structure.
pub async fn prepare_workspace(
    Json(payload): Json<PrepareWorkspaceRequestPayload>,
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
pub async fn cleanup_workspace(
    Json(payload): Json<CleanupWorkspaceRequestPayload>,
) -> ServerResult<Json<()>> {
    cleanup_workspace_local(&payload.cleanup_token, &payload.exec_path)
        .await
        .map_err(|err| ServerError::BadRequest(format!("cleanup workspace failed: {err}")))?;
    Ok(Json(()))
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

    #[tokio::test]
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

        let Json(prepared) = prepare_workspace(Json(payload)).await.expect("prepare workspace");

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
    async fn cleanup_workspace_empty_token_is_noop() {
        let payload = CleanupWorkspaceRequestPayload {
            cleanup_token: String::new(),
            exec_path: std::env::temp_dir(),
        };

        let _ = cleanup_workspace(Json(payload)).await.expect("cleanup workspace");
    }
}
