// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `StartingPointProvider` trait — read and mutating operations.
//!
//! This trait defines the interface for managing starting points within
//! a single execution environment. Each environment (host, container, VM)
//! runs its own instance behind a REST access point.
//!
//! **Layer 2 vs Layer 1**: This trait is repository- and build-aware.
//! It wraps a `FsSnapshotProvider` (Layer 1) and adds repo+commit+build
//! lifecycle semantics. It does NOT duplicate `FsSnapshotProvider`.

use ah_domain_types::fs_snapshots::WorkingCopyMode;
use ah_domain_types::starting_point::{
    BuildConfig, StartingPoint, StartingPointId, StartingPointKind, StorageStats,
};
use ah_fs_snapshots_traits::PreparedWorkspace;
use anyhow::Result;
use async_trait::async_trait;

/// Trait for managing starting points within a single execution environment.
///
/// Each environment (host, long-lived container, long-lived VM) runs its
/// own instance of this trait behind a REST access point. The host interacts
/// with remote environments by calling their REST API — there is no
/// `RemoteStartingPointProvider`.
///
/// # Read-only operations (M1)
///
/// `list`, `find`, `get`, and `storage_stats` query existing starting points
/// without side effects.
///
/// # Mutating operations (M3)
///
/// `create_clean_clone`, `create_clean_build`, `capture_dirty`,
/// `prepare_workspace`, and `delete` create, materialise, or remove
/// starting points and their backing snapshots.
#[async_trait]
pub trait StartingPointProvider: Send + Sync {
    // -----------------------------------------------------------------
    // Read-only operations (M1)
    // -----------------------------------------------------------------

    /// List available starting points for a repository.
    ///
    /// Returns all active (non-tombstoned) starting points associated with
    /// the given repository URL, ordered by creation time (newest first).
    async fn list(&self, repo_url: &str) -> Result<Vec<StartingPoint>>;

    /// Find a starting point matching the given criteria.
    ///
    /// Searches for starting points by repository URL and commit hash,
    /// optionally filtered by kind. Returns the best match (newest) or
    /// `None` if no match is found.
    ///
    /// Tombstoned records (backing snapshot missing) are excluded from results.
    async fn find(
        &self,
        repo_url: &str,
        commit: &str,
        kind: Option<StartingPointKind>,
    ) -> Result<Option<StartingPoint>>;

    /// Get a specific starting point by ID.
    ///
    /// Returns an error if the starting point does not exist. If the backing
    /// snapshot is missing, the record is tombstoned (self-healing) and an
    /// error is returned.
    async fn get(&self, id: &StartingPointId) -> Result<StartingPoint>;

    /// Get storage statistics across all starting points.
    ///
    /// Returns aggregate statistics including total size, count, and
    /// per-repository breakdowns.
    async fn storage_stats(&self) -> Result<StorageStats>;

    // -----------------------------------------------------------------
    // Mutating operations (M3)
    // -----------------------------------------------------------------

    /// Create a clean clone starting point: branch from current workspace,
    /// run VCS cleanup to produce a pristine checkout, snapshot the result.
    ///
    /// The clean clone contains only VCS-tracked files — no build artifacts,
    /// editor configs, or developer state. For environments using CoW
    /// filesystems, this is created by snapshotting and then running
    /// `git clean -fdx && git checkout .` (or equivalent) on the branch.
    async fn create_clean_clone(&self, repo_url: &str, commit: &str) -> Result<StartingPoint>;

    /// Create a clean build starting point: start from a clean clone (or
    /// a previous clean build for incremental builds), run build-command,
    /// snapshot the result.
    ///
    /// If a clean clone for the given commit exists, uses it as the base.
    /// If a previous clean build exists for an ancestor commit, uses that
    /// for incremental build benefits.
    async fn create_clean_build(
        &self,
        repo_url: &str,
        commit: &str,
        build_config: &BuildConfig,
    ) -> Result<StartingPoint>;

    /// Capture a dirty starting point from current working copy.
    ///
    /// Snapshots the workspace in its current state, including uncommitted
    /// changes, partially built artifacts, and developer-specific state.
    async fn capture_dirty(&self, workspace: &PreparedWorkspace) -> Result<StartingPoint>;

    /// Prepare a workspace from a starting point for agent execution.
    ///
    /// Creates a new writable branch from the starting point's snapshot,
    /// ready for an agent to execute in. The `WorkingCopyMode` controls
    /// how the writable workspace is created (overlay, worktree, etc.).
    ///
    /// `WorkingCopyMode` is the existing enum from
    /// `crates/ah-domain-types/src/fs_snapshots.rs`.
    async fn prepare_workspace(
        &self,
        starting_point: &StartingPoint,
        working_copy_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace>;

    /// Reclaim a workspace returned by [`Self::prepare_workspace`].
    ///
    /// Callers must invoke this on every completion and error path. The
    /// provider owns the cleanup-token format and may need privileged
    /// filesystem operations, so deleting `exec_path` directly is neither
    /// portable nor sufficient for snapshot-backed workspaces.
    async fn cleanup_workspace(&self, workspace: &PreparedWorkspace) -> Result<()>;

    /// Delete a starting point and reclaim storage.
    ///
    /// Removes the starting point's backing snapshot and metadata.
    /// Returns an error if the starting point is currently in use.
    async fn delete(&self, id: &StartingPointId) -> Result<()>;
}
