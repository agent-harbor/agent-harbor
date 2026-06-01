// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Common traits and types for filesystem snapshot providers.
//!
//! This crate contains the shared abstractions used by all filesystem snapshot providers
//! to avoid circular dependencies between the main crate and provider implementations.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub mod error;

/// Result type for filesystem snapshot operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Error type for filesystem snapshot operations.
pub use error::Error;

// Re-export domain types for convenience
pub use ah_domain_types::{SnapshotProviderKind, WorkingCopyMode};

/// Capabilities detected for a provider on a given repository path.
#[derive(Clone, Debug)]
pub struct ProviderCapabilities {
    /// The kind of provider.
    pub kind: SnapshotProviderKind,
    /// Capability score (higher is better, 0-100).
    pub score: u8,
    /// Whether this provider supports copy-on-write overlay mode.
    pub supports_cow_overlay: bool,
    /// Detection notes shown in diagnostics.
    pub notes: Vec<String>,
    /// Provider-specific metadata extracted during detection.
    ///
    /// Keys and values are provider-defined. These are surfaced as `provider_data`
    /// in CLI health output (both human-readable and JSON).
    pub metadata: HashMap<String, String>,
}

/// A prepared workspace ready for agent execution.
#[derive(Clone, Debug)]
pub struct PreparedWorkspace {
    /// Path where agent processes should run.
    pub exec_path: PathBuf,
    /// The working copy mode used.
    pub working_copy: WorkingCopyMode,
    /// The provider kind used.
    pub provider: SnapshotProviderKind,
    /// Opaque handle for idempotent teardown across crashes/process boundaries.
    pub cleanup_token: String,
}

/// Reference to a snapshot created by a provider.
#[derive(Clone, Debug)]
pub struct SnapshotRef {
    /// Provider-opaque snapshot identifier.
    pub id: String,
    /// Optional user-visible label.
    pub label: Option<String>,
    /// Provider kind that created this snapshot.
    pub provider: SnapshotProviderKind,
    /// Additional metadata.
    pub meta: HashMap<String, String>,
}

/// Information about a snapshot.
#[derive(Clone, Debug)]
pub struct SnapshotInfo {
    /// The snapshot reference.
    pub snapshot: SnapshotRef,
    /// When the snapshot was created (Unix timestamp).
    pub created_at: u64,
    /// Optional session ID this snapshot belongs to.
    pub session_id: Option<String>,
}

/// Disk-usage figures for a snapshot.
///
/// The benchmark suite uses this to attribute snapshot cost per backend
/// (ZFS, btrfs, AgentFS) rather than reporting only the logical working-tree
/// size, which is just an upper bound.
#[derive(Clone, Debug, Default)]
pub struct SnapshotUsage {
    /// Bytes uniquely held by this snapshot — the on-disk delta vs the
    /// parent snapshot, what would actually be freed if this snapshot
    /// were destroyed. `None` when the provider can't (yet) report it.
    pub used_bytes: Option<u64>,
    /// Total content bytes visible through this snapshot. Equals or
    /// exceeds `used_bytes` (the remainder is shared with parents/siblings).
    /// `None` when not reportable.
    pub referenced_bytes: Option<u64>,
    /// Whether this snapshot actually captures file content.
    ///
    /// `false` for interpose-mode AgentFS snapshots: the upper VFS only
    /// holds metadata, and workspace-passthrough writes land on the host
    /// fs outside the daemon's view, so the snapshot doesn't carry
    /// content. Reporting any positive byte count would be misleading.
    pub captures_content: bool,
    /// Optional human-readable explanation (e.g. "metadata only").
    pub notes: Option<String>,
}

/// Generate a unique identifier for resources.
/// This function provides thread-safe, globally unique identifiers across all snapshot providers.
pub fn generate_unique_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("ah_{}_{}_{}", std::process::id(), timestamp, counter)
}

/// Core trait for filesystem snapshot providers.
pub trait FsSnapshotProvider: Send + Sync {
    /// Return the kind of this provider.
    fn kind(&self) -> SnapshotProviderKind;

    /// Detect capabilities for the current host/repo.
    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities;

    /// Create a session workspace (independent or in-place) for the selected working-copy mode.
    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace>;

    /// Prepare a writable workspace by reusing an existing branch/clone/worktree.
    ///
    /// This method allows files to persist across sandbox invocations by binding
    /// to an existing branch instead of creating a new one each time.
    ///
    /// The `branch_id` format is provider-specific:
    /// - **ZFS**: Clone name (e.g., `dataset-ah_clone_xxx`) or path
    /// - **Btrfs**: Subvolume path (e.g., `/path/to/ah_branch_xxx`)
    /// - **Git**: Worktree path or identifier
    /// - **AgentFS**: Branch ID string
    ///
    /// # Arguments
    /// * `repo` - The repository path
    /// * `mode` - The working copy mode to use
    /// * `branch_id` - The provider-specific branch/clone/worktree identifier to reuse
    ///
    /// # Returns
    /// A `PreparedWorkspace` bound to the existing branch, or an error if the
    /// branch doesn't exist or cannot be reused.
    fn prepare_writable_workspace_with_branch(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
        branch_id: &str,
    ) -> Result<PreparedWorkspace> {
        // Default implementation: providers that don't support branch reuse return an error
        let _ = (repo, mode, branch_id);
        Err(Error::provider(format!(
            "{:?} provider does not support branch reuse",
            self.kind()
        )))
    }

    /// Snapshot current workspace state; label is optional UI hint.
    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> Result<SnapshotRef>;

    /// Read-only inspection mount for a snapshot (optional).
    fn mount_readonly(&self, snap: &SnapshotRef) -> Result<PathBuf>;

    /// Create a new writable workspace (branch) from a snapshot.
    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace>;

    /// List all snapshots for a directory.
    fn list_snapshots(&self, directory: &Path) -> Result<Vec<SnapshotInfo>>;

    /// Report disk-usage figures for a snapshot.
    ///
    /// Returns `Some` per-byte counts for providers that can introspect
    /// the underlying storage (ZFS via `zfs list -o used,referenced`,
    /// btrfs via `qgroup show -e`, AgentFS via the daemon's content
    /// store). The default implementation returns `None` for both byte
    /// counts and a note explaining that this provider doesn't yet
    /// expose per-snapshot usage; callers should treat the working-tree
    /// size (`du -sb`) as the logical upper bound in that case.
    ///
    /// `captures_content` defaults to `true` — providers whose snapshots
    /// are metadata-only (notably the interpose AgentFS path with a
    /// HostFs backstore) must override and set this to `false` so the
    /// bench harness doesn't attribute disk savings to a snapshot that
    /// isn't actually holding the bytes.
    fn snapshot_usage(&self, snap: &SnapshotRef) -> Result<SnapshotUsage> {
        let _ = snap;
        Ok(SnapshotUsage {
            used_bytes: None,
            referenced_bytes: None,
            captures_content: true,
            notes: Some(format!(
                "{:?} provider does not yet report per-snapshot disk usage; \
                 logical working-tree size is the upper bound",
                self.kind()
            )),
        })
    }

    /// Cleanup/destroy any resources created by this provider (workspaces, mounts).
    fn cleanup(&self, token: &str) -> Result<()>;
}
