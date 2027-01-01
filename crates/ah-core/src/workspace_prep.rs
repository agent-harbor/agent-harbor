// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace preparation behind the daemon control-plane RPC. M13d (N4a–N4g).
//!
//! This module owns the request/response payload schema for the
//! `PrepareWorkspace` RPC and the reusable helpers the daemon dispatches
//! to. The daemon intentionally does **not** depend on `ah-fs-snapshots`
//! or `ah-cli`; instead, the local-mode dispatcher shells out to the
//! existing `ah agent workspace prepare` and `ah agent workspace cleanup`
//! subcommands, which already wrap `prepare_workspace_with_fallback` and
//! the provider-specific cleanup logic. Sub-process invocation also
//! mirrors what `local_task_manager::prepare_workspace_inner` does today,
//! so the behavior is identical to the in-process path.
//!
//! # Where the moved code lives
//!
//! `crates/ah-cli/src/sandbox.rs::prepare_workspace_with_fallback` is the
//! authoritative implementation. M13d does **not** move that function;
//! the daemon reuses it via the `ah` subprocess entry point.
//! `prepare_workspace_with_fallback` would have to either move into
//! `ah-fs-snapshots` (its natural home) or split into a smaller crate
//! to be linkable from the daemon directly. Both options would force a
//! sweep of `FsSnapshotsType` (clap-tied enum in `ah-cli/src/tui.rs`)
//! out of `ah-cli`, which is a larger refactor than M13d's scope.
//! Going the subprocess route keeps the contract centralized while
//! avoiding the move.

use ah_fs_snapshots_traits::WorkingCopyMode;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::task_manager::StartingPoint;

/// JSON-in-SSZ payload for `PrepareWorkspaceRequest::payload_json`.
///
/// Carries the inputs `prepare_workspace_with_fallback` needs (plus the
/// starting point for branch creation) so the daemon can mirror today's
/// CLI flow without an out-of-band side channel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrepareWorkspaceRequestPayload {
    pub repo_path: PathBuf,
    pub starting_point: StartingPoint,
    pub working_copy_mode: WorkingCopyMode,
    /// Optional fs-snapshot provider hint (one of "auto", "git", "zfs",
    /// "btrfs", "agentharborfs", "agentharborfs-fuse", "agentharborfs-interpose",
    /// "agentharborfs-fskit", "disable"). If `None`, the daemon defaults to
    /// "auto".
    #[serde(default)]
    pub fs_snapshots: Option<String>,
    /// Optional task ID to use as the new branch name (fed to
    /// `--task-id` of `ah agent workspace prepare`).
    #[serde(default)]
    pub task_id: Option<String>,
}

/// Where the prepared workspace lives. `Local` paths are valid on the
/// caller's filesystem. `Remote` paths are valid on the executor that
/// owns the session; the follower never opens them directly (M13e2's
/// `OpenSessionSocketTunnel` bridges to them).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostHandle {
    Local,
    Remote {
        executor_id: String,
        session_socket_path: PathBuf,
    },
}

/// Result of `PrepareWorkspaceRequest`: the payload encoded into
/// `PrepareWorkspaceResponse::result_json` is a `Result<PreparedWorkspace,
/// String>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreparedWorkspace {
    pub path: PathBuf,
    pub snapshot_ref: Option<String>,
    pub cleanup_token: Option<String>,
    pub host_handle: HostHandle,
}

/// JSON payload for REST `POST /api/v1/workspaces/cleanup`.
///
/// The control-plane RPC keeps these fields directly in its SSZ envelope,
/// while REST uses this small JSON body so the remote cleanup contract stays
/// structurally aligned with the RPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupWorkspaceRequestPayload {
    pub cleanup_token: String,
    pub exec_path: PathBuf,
}

/// Find the `ah` binary the daemon should shell out to.
///
/// Mirrors `local_task_manager::prepare_workspace_inner`'s strategy of
/// asking the `agent_executor` for the canonical path. Falls back to
/// `which("ah")` so unit tests that don't preload an executor still
/// have a working invocation.
pub fn ah_binary_path() -> Result<PathBuf, String> {
    if let Ok(path) = crate::agent_executor::ah_full_path() {
        return Ok(PathBuf::from(path));
    }
    which::which("ah").map_err(|e| format!("Failed to locate ah binary: {}", e))
}

/// The arguments of the `ah branch create` that prepares `payload`'s workspace.
///
/// The request does not say whether the session will run in a sandbox, so the
/// branch is asked for as a sandboxed session's (`specs/Configuration.md`
/// § "[branch] Section").
fn branch_create_args(
    payload: &PrepareWorkspaceRequestPayload,
    starting_dir: &std::path::Path,
) -> Vec<String> {
    let working_copy_arg = match payload.working_copy_mode {
        WorkingCopyMode::Isolated => "isolated",
        WorkingCopyMode::CowOverlay => "cow-overlay",
        WorkingCopyMode::Worktree => "worktree",
        WorkingCopyMode::InPlace => "in-place",
    };

    let mut args: Vec<String> = vec![
        "branch".to_string(),
        "create".to_string(),
        "--json".to_string(),
        "--working-copy".to_string(),
        working_copy_arg.to_string(),
        "--cwd".to_string(),
        starting_dir.to_string_lossy().to_string(),
    ];

    if let Some(fs) = &payload.fs_snapshots {
        let trimmed = fs.trim();
        if !trimmed.is_empty() && trimmed != "disable" {
            args.push("--fs-snapshots".to_string());
            args.push(trimmed.to_string());
        }
    }

    if let Some(task_id) = &payload.task_id {
        if !task_id.is_empty() {
            args.push("--task-id".to_string());
            args.push(task_id.clone());
        }
    }

    if let StartingPoint::RepositoryBranch { branch, .. } = &payload.starting_point {
        if !branch.is_empty() {
            args.push("--base-branch".to_string());
            args.push(branch.clone());
        }
    }

    args.extend(crate::branch_ops::sandbox_arg(true).map(str::to_string));
    args
}

/// Local-mode dispatcher: shells out to `ah agent workspace prepare` and
/// parses the JSON output into a `PreparedWorkspace`.
///
/// This is the same subprocess path used by
/// `local_task_manager::prepare_workspace_inner`, but lifted into a
/// reusable function so the daemon can drive it without the
/// `LocalTaskManager` wrapping.
pub async fn prepare_workspace_local(
    payload: &PrepareWorkspaceRequestPayload,
) -> Result<PreparedWorkspace, String> {
    use std::process::Stdio;

    let starting_dir = if payload.repo_path.as_os_str().is_empty() {
        std::env::current_dir().map_err(|e| format!("get cwd: {}", e))?
    } else {
        payload.repo_path.clone()
    };

    // For InPlace mode, no subprocess: the workspace is the starting
    // dir as-is. This mirrors `prepare_workspace_inner`'s short-circuit
    // and `WorkspacePrepareArgs::run`'s in-place branch.
    if payload.working_copy_mode == WorkingCopyMode::InPlace {
        return Ok(PreparedWorkspace {
            path: starting_dir,
            snapshot_ref: None,
            cleanup_token: None,
            host_handle: HostHandle::Local,
        });
    }

    let ah_path = ah_binary_path()?;

    let args = branch_create_args(payload, &starting_dir);

    tracing::debug!(
        ah = %ah_path.display(),
        ?args,
        "PrepareWorkspace: invoking ah branch create"
    );

    let output = tokio::process::Command::new(&ah_path)
        .args(&args)
        .env("AH_BRANCH_EPHEMERAL_OWNER", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| format!("Failed to spawn ah subprocess: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ah branch create failed: {}", stderr));
    }

    let stdout = String::from_utf8(output.stdout)
        .map_err(|e| format!("Failed to parse stdout as UTF-8: {}", e))?;

    let parsed: ah_domain_types::WorkspacePrepareOutput = serde_json::from_str(&stdout)
        .map_err(|e| format!("Failed to parse JSON: {}. Output: {}", e, stdout.trim()))?;

    for reason in &parsed.skipped_hooks {
        tracing::warn!("{reason}");
    }

    Ok(PreparedWorkspace {
        path: parsed.exec_path,
        snapshot_ref: None,
        cleanup_token: parsed.cleanup_token,
        host_handle: HostHandle::Local,
    })
}

/// Local-mode cleanup: shells out to `ah agent workspace cleanup`,
/// which dispatches to the right snapshot provider based on the
/// cleanup-token prefix.
pub async fn cleanup_workspace_local(
    cleanup_token: &str,
    exec_path: &std::path::Path,
) -> Result<(), String> {
    use std::process::Stdio;

    if cleanup_token.is_empty() {
        // No-op: the daemon was asked to clean up an InPlace or
        // disabled-provider workspace.
        return Ok(());
    }

    let ah_path = ah_binary_path()?;

    let args: Vec<String> = vec![
        "agent".to_string(),
        "workspace".to_string(),
        "cleanup".to_string(),
        "--cleanup-token".to_string(),
        cleanup_token.to_string(),
        "--exec-path".to_string(),
        exec_path.to_string_lossy().to_string(),
    ];

    let output = tokio::process::Command::new(&ah_path)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| format!("Failed to spawn ah subprocess: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ah agent workspace cleanup failed: {}", stderr));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn payload_roundtrip_inplace() {
        let p = PrepareWorkspaceRequestPayload {
            repo_path: PathBuf::from("/tmp/r"),
            starting_point: StartingPoint::RepositoryBranch {
                repository: "/tmp/r".to_string(),
                branch: "main".to_string(),
            },
            working_copy_mode: WorkingCopyMode::InPlace,
            fs_snapshots: Some("auto".to_string()),
            task_id: Some("t-1".to_string()),
        };
        let s = serde_json::to_string(&p).expect("encode");
        let d: PrepareWorkspaceRequestPayload = serde_json::from_str(&s).expect("decode");
        assert_eq!(p, d);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn prepared_workspace_roundtrip() {
        let pw = PreparedWorkspace {
            path: PathBuf::from("/tmp/r"),
            snapshot_ref: Some("snap-1".to_string()),
            cleanup_token: Some("git:abc".to_string()),
            host_handle: HostHandle::Local,
        };
        let s = serde_json::to_string(&pw).expect("encode");
        let d: PreparedWorkspace = serde_json::from_str(&s).expect("decode");
        assert_eq!(pw, d);

        let pw2 = PreparedWorkspace {
            path: PathBuf::from("/remote/path"),
            snapshot_ref: None,
            cleanup_token: None,
            host_handle: HostHandle::Remote {
                executor_id: "exec-7".to_string(),
                session_socket_path: PathBuf::from("/run/sess.sock"),
            },
        };
        let s2 = serde_json::to_string(&pw2).expect("encode2");
        let d2: PreparedWorkspace = serde_json::from_str(&s2).expect("decode2");
        assert_eq!(pw2, d2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cleanup_payload_roundtrip() {
        let payload = CleanupWorkspaceRequestPayload {
            cleanup_token: "git:abc".to_string(),
            exec_path: PathBuf::from("/tmp/exec"),
        };
        let s = serde_json::to_string(&payload).expect("encode");
        let d: CleanupWorkspaceRequestPayload = serde_json::from_str(&s).expect("decode");
        assert_eq!(payload, d);
    }

    /// The request does not know whether a sandbox follows, so it counts as one
    /// that does.
    #[test]
    fn a_prepared_workspace_is_asked_for_as_a_sandboxed_sessions() {
        let payload = PrepareWorkspaceRequestPayload {
            repo_path: PathBuf::from("/w"),
            starting_point: StartingPoint::RepositoryBranch {
                repository: "/w".to_string(),
                branch: "main".to_string(),
            },
            working_copy_mode: WorkingCopyMode::Worktree,
            fs_snapshots: Some("git".to_string()),
            task_id: Some("t-1".to_string()),
        };
        let args = branch_create_args(&payload, std::path::Path::new("/w"));
        assert_eq!(args[..3], ["branch", "create", "--json"]);
        assert!(
            args.iter().any(|arg| arg == crate::branch_ops::FOR_SANDBOX_OPTION),
            "asked without a sandbox: {args:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn cleanup_with_empty_token_is_noop() {
        let r = cleanup_workspace_local("", std::path::Path::new("/tmp/r")).await;
        assert!(r.is_ok());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prepare_inplace_short_circuits_subprocess() {
        let payload = PrepareWorkspaceRequestPayload {
            repo_path: PathBuf::from("/tmp"),
            starting_point: StartingPoint::RepositoryBranch {
                repository: "/tmp".to_string(),
                branch: "".to_string(),
            },
            working_copy_mode: WorkingCopyMode::InPlace,
            fs_snapshots: None,
            task_id: None,
        };
        let prepared = prepare_workspace_local(&payload).await.expect("inplace");
        assert_eq!(prepared.path, PathBuf::from("/tmp"));
        assert_eq!(prepared.cleanup_token, None);
        assert_eq!(prepared.host_handle, HostHandle::Local);
    }
}
