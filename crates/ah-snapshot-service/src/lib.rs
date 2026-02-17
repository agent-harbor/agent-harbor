// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Snapshot helper shared by CLI, REST, and ACP paths.
//!
//! Responsibilities:
//! - Select the appropriate snapshot provider for a workspace
//! - Build a `PreparedWorkspace`
//! - Call `snapshot_now`
//! - Optionally notify the recorder via IPC (same behavior as `ah agent fs snapshot`)
//!
//! This keeps snapshot orchestration in a small, reusable crate rather than
//! duplicating it in higher layers.

use ah_fs_snapshots::{
    PreparedWorkspace, SnapshotProviderKind, SnapshotRef, WorkingCopyMode, provider_for_kind,
};
use ah_recorder::IpcClient;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tokio::task::spawn_blocking;
use tracing::warn;

/// Request parameters for taking a snapshot.
#[derive(Debug, Clone)]
pub struct SnapshotRequest {
    /// Path to the workspace where the snapshot should be taken.
    pub workspace_path: PathBuf,
    /// Optional provider override (e.g. from session/workspace provisioning).
    ///
    /// When unset, `take_snapshot` auto-detects the provider from `workspace_path`.
    pub provider_kind: Option<SnapshotProviderKind>,
    /// Working copy mode; defaults to in-place when using `from_workspace`.
    pub working_copy: WorkingCopyMode,
    /// Optional user-visible label.
    pub label: Option<String>,
    /// Optional cleanup token for provider teardown.
    pub cleanup_token: Option<String>,
    /// Optional recorder IPC socket to notify after snapshot creation.
    pub recorder_socket: Option<PathBuf>,
}

impl SnapshotRequest {
    /// Convenience builder for an in-place workspace.
    pub fn from_workspace(path: impl AsRef<Path>) -> Self {
        Self {
            workspace_path: path.as_ref().to_path_buf(),
            provider_kind: None,
            working_copy: WorkingCopyMode::InPlace,
            label: None,
            cleanup_token: None,
            recorder_socket: std::env::var_os("AH_RECORDER_IPC_SOCKET").map(PathBuf::from),
        }
    }
}

/// Result of creating a snapshot.
#[derive(Debug, Clone)]
pub struct SnapshotResult {
    pub snapshot: SnapshotRef,
}

/// Create a filesystem snapshot; callers should await to preserve ordering.
pub async fn take_snapshot(req: SnapshotRequest) -> Result<SnapshotResult> {
    let workspace_path = req.workspace_path.clone();
    let label = req.label.clone();
    let provider_kind = req.provider_kind.unwrap_or(SnapshotProviderKind::Auto);
    let cleanup_token = req
        .cleanup_token
        .unwrap_or_else(|| format!("auto:{}", workspace_path.display()));
    let recorder_socket = req.recorder_socket.clone();
    let working_copy = req.working_copy;

    let label_for_blocking = label.clone();
    let cleanup_token_for_blocking = cleanup_token.clone();

    let snapshot: SnapshotRef = spawn_blocking(move || -> Result<SnapshotRef> {
        let provider = provider_for_kind(provider_kind, &workspace_path)
            .context("select snapshot provider")?;
        let prepared = PreparedWorkspace {
            exec_path: workspace_path.clone(),
            working_copy,
            provider: provider.kind(),
            cleanup_token: cleanup_token_for_blocking,
        };
        provider
            .snapshot_now(&prepared, label_for_blocking.as_deref())
            .context("snapshot_now")
    })
    .await??;

    if let Some(socket) = recorder_socket {
        let client = IpcClient::new(socket);
        if let Err(err) = client
            .notify_snapshot(0, label.clone().unwrap_or_else(|| snapshot.id.clone()))
            .await
        {
            // Recorder notification is best-effort; warn and continue.
            warn!(error = %err, "failed to notify recorder about snapshot");
        }
    }

    Ok(SnapshotResult { snapshot })
}
