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

/// Well-known path for sandbox context, written by the sandbox executor into
/// the sandbox's private `/tmp` tmpfs. Read by `ah agent fs snapshot` to
/// discover the active provider and cleanup token without auto-detection.
/// This file is invisible outside the sandbox's mount namespace and cannot
/// be accidentally committed.
/// Well-known path for sandbox context.
///
/// Uses `/run/ah/sandbox-context` rather than `/tmp/` because the sandbox
/// may skip the `/tmp` tmpfs mount when bind-mount targets exist under
/// `/tmp` (e.g. an AgentFS FUSE mount at `/tmp/agentfs`), which would
/// cause the file to leak onto the host filesystem. `/run` is always a
/// tmpfs on Linux, so the sandbox can mount a fresh per-session tmpfs
/// over `/run` to make this write succeed without touching host state.
/// See `init_files` materialization in
/// `crates/sandbox-core/src/process/mod.rs` — the shadow logic also
/// rbinds host `/run` entries back into place so NixOS's
/// `/run/current-system` (PATH anchor) and `/run/systemd/resolve/...`
/// (DNS resolver chain via `/etc/resolv.conf`) stay reachable inside
/// the sandbox.
pub const SANDBOX_CONTEXT_PATH: &str = "/run/ah/sandbox-context";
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
    /// Snapshot provider selection. Defaults to [`SnapshotProviderKind::Auto`].
    pub provider: SnapshotProviderKind,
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
            provider: SnapshotProviderKind::Auto,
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
    /// Disk-usage figures for the freshly-created snapshot. The bench
    /// harness uses this to attribute per-phase storage cost per
    /// backend; providers that don't yet introspect their snapshots
    /// (or whose snapshots are metadata-only, e.g. AgentFS interpose)
    /// populate the byte fields with `None` and put an explanatory
    /// string in `notes`.
    pub usage: ah_fs_snapshots::SnapshotUsage,
}

/// Sandbox context read from [`SANDBOX_CONTEXT_PATH`].
///
/// The `workspace_token` identifies the active workspace/branch for snapshot
/// operations. The sandbox launcher is responsible for cleanup — this token
/// is only used here to tell the provider *which workspace* to snapshot.
#[derive(Debug, Clone)]
pub struct SandboxContext {
    pub provider: SnapshotProviderKind,
    /// Identifies the workspace/branch to snapshot (same value as the sandbox's
    /// cleanup token, but used here only as a workspace identifier).
    pub workspace_token: String,
    pub daemon_socket: Option<String>,
}

/// Try to read sandbox context from the well-known path.
/// Returns `None` if the file doesn't exist (i.e. not running inside a sandbox).
pub fn read_sandbox_context() -> Option<SandboxContext> {
    let content = std::fs::read_to_string(SANDBOX_CONTEXT_PATH).ok()?;
    // Minimal JSON parsing without pulling in serde_json.
    let get_field = |key: &str| -> Option<String> {
        let pattern = format!("\"{}\"", key);
        let idx = content.find(&pattern)?;
        let rest = &content[idx + pattern.len()..];
        let colon = rest.find(':')?;
        let rest = &rest[colon + 1..];
        let quote_start = rest.find('"')?;
        let rest = &rest[quote_start + 1..];
        let quote_end = rest.find('"')?;
        Some(rest[..quote_end].to_string())
    };

    let provider_str = get_field("provider")?;
    let provider = match provider_str.as_str() {
        "git" => SnapshotProviderKind::Git,
        "zfs" => SnapshotProviderKind::Zfs,
        "btrfs" => SnapshotProviderKind::Btrfs,
        "agentfs" => SnapshotProviderKind::AgentFs,
        _ => SnapshotProviderKind::Auto,
    };
    // Accept both "cleanup_token" (legacy) and "workspace_token" field names.
    let workspace_token = get_field("workspace_token").or_else(|| get_field("cleanup_token"))?;
    let daemon_socket = get_field("daemon_socket").filter(|s| !s.is_empty());

    Some(SandboxContext {
        provider,
        workspace_token,
        daemon_socket,
    })
}

/// Create a filesystem snapshot; callers should await to preserve ordering.
pub async fn take_snapshot(req: SnapshotRequest) -> Result<SnapshotResult> {
    let workspace_path = req.workspace_path.clone();
    let label = req.label.clone();
    let provider_kind = req.provider.clone();
    let cleanup_token = req
        .cleanup_token
        .unwrap_or_else(|| format!("auto:{}", workspace_path.display()));
    let recorder_socket = req.recorder_socket.clone();
    let working_copy = req.working_copy;

    let label_for_blocking = label.clone();
    let cleanup_token_for_blocking = cleanup_token.clone();

    let (snapshot, usage): (SnapshotRef, ah_fs_snapshots::SnapshotUsage) = spawn_blocking(
        move || -> Result<(SnapshotRef, ah_fs_snapshots::SnapshotUsage)> {
            // When the provider kind is already known (e.g. from sandbox context),
            // create the provider directly without capability detection. Detection
            // may fail inside a sandbox where the bind-mounted workspace doesn't
            // pass the provider's filesystem probes.
            let provider = match provider_kind {
                SnapshotProviderKind::Git => Box::new(ah_fs_snapshots::GitProvider::new())
                    as Box<dyn ah_fs_snapshots::FsSnapshotProvider>,
                _ => {
                    // For other providers (ZFS, Btrfs, AgentFS, Auto), use
                    // capability detection since they need daemon access.
                    provider_for_kind(&workspace_path, provider_kind)
                        .context("select snapshot provider")?
                }
            };
            let prepared = PreparedWorkspace {
                exec_path: workspace_path.clone(),
                working_copy,
                provider: provider.kind(),
                cleanup_token: cleanup_token_for_blocking,
            };
            let snap = provider
                .snapshot_now(&prepared, label_for_blocking.as_deref())
                .context("snapshot_now")?;
            // Usage probe runs in the same blocking thread so we don't
            // double-await. Failures here are non-fatal — fall back to
            // an empty usage report.
            let usage = provider.snapshot_usage(&snap).unwrap_or_else(|err| {
                ah_fs_snapshots::SnapshotUsage {
                    used_bytes: None,
                    referenced_bytes: None,
                    captures_content: true,
                    notes: Some(format!("snapshot_usage probe failed: {}", err)),
                }
            });
            Ok((snap, usage))
        },
    )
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

    Ok(SnapshotResult { snapshot, usage })
}
