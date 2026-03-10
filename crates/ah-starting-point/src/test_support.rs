// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test doubles for `StartingPointProvider` and `FsSnapshotProvider`.
//!
//! [`InMemoryStartingPointProvider`] stores starting points in a
//! `HashMap` in memory. It does NOT exercise real VCS or filesystem
//! operations — it is purely for verifying CRUD semantics of the
//! trait contract in unit and integration tests.
//!
//! [`StubFsSnapshotProvider`] is a minimal Layer 1 stub that implements
//! [`FsSnapshotProvider`] with deterministic, in-memory behaviour. It is
//! used as the backing provider for [`HostFsStartingPointProvider`] in
//! tests that need to exercise the Layer 2 -> Layer 1 bridge without
//! requiring a real filesystem.
//!
//! For real integration testing with AgentFS `FsCore`, see the M2
//! test infrastructure.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{
    BuildConfig, StartingPoint, StartingPointId, StartingPointKind, StorageBackend, StorageStats,
};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo, SnapshotRef,
};
use anyhow::{Context, Result};
use async_trait::async_trait;

use crate::provider::StartingPointProvider;

/// A minimal in-memory `StartingPointProvider` for testing the trait contract.
///
/// This provider stores starting points in a `Vec` protected by `Arc<Mutex<...>>`
/// (for `Send + Sync`). It does NOT exercise real VCS or filesystem operations —
/// it is purely for verifying CRUD semantics of the trait.
///
/// IDs are generated from a monotonic counter (`sp-1`, `sp-2`, ...) so that
/// tests get deterministic, predictable identifiers.
pub struct InMemoryStartingPointProvider {
    /// All stored starting points.
    entries: Arc<Mutex<Vec<StartingPoint>>>,
    /// Monotonic counter for generating unique IDs.
    next_id: AtomicU64,
}

impl InMemoryStartingPointProvider {
    /// Create a new, empty in-memory provider.
    pub fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(Vec::new())),
            next_id: AtomicU64::new(1),
        }
    }

    /// Generate the next unique starting point ID (e.g. `sp-1`, `sp-2`).
    fn next_id(&self) -> StartingPointId {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        StartingPointId::new(format!("sp-{n}"))
    }

    /// Insert a starting point into the store and return a clone of it.
    fn insert(&self, sp: StartingPoint) -> Result<StartingPoint> {
        let mut entries = self.entries.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;
        entries.push(sp.clone());
        Ok(sp)
    }

    /// Create a [`StartingPoint`] with the given parameters and sensible
    /// defaults for fields that are not relevant in the in-memory context.
    fn make_starting_point(
        &self,
        kind: StartingPointKind,
        repo_url: &str,
        commit: &str,
    ) -> StartingPoint {
        let id = self.next_id();
        StartingPoint {
            id,
            kind,
            repo_url: repo_url.to_owned(),
            base_commit: commit.to_owned(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: format!("inmem-snap-{}", self.next_id.load(Ordering::Relaxed) - 1),
                provider_kind: SnapshotProviderKind::Git,
                snapshot_meta: HashMap::new(),
            },
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 0,
            creation_duration: Duration::ZERO,
        }
    }
}

impl Default for InMemoryStartingPointProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl StartingPointProvider for InMemoryStartingPointProvider {
    // -----------------------------------------------------------------
    // Read-only operations
    // -----------------------------------------------------------------

    async fn list(&self, repo_url: &str) -> Result<Vec<StartingPoint>> {
        let entries = self.entries.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let mut matched: Vec<StartingPoint> =
            entries.iter().filter(|sp| sp.repo_url == repo_url).cloned().collect();

        // Newest first.
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched)
    }

    async fn find(
        &self,
        repo_url: &str,
        commit: &str,
        kind: Option<StartingPointKind>,
    ) -> Result<Option<StartingPoint>> {
        let entries = self.entries.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let mut matched: Vec<&StartingPoint> = entries
            .iter()
            .filter(|sp| sp.repo_url == repo_url && sp.base_commit == commit)
            .filter(|sp| kind.is_none_or(|k| sp.kind == k))
            .collect();

        // Return the newest match.
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched.first().cloned().cloned())
    }

    async fn get(&self, id: &StartingPointId) -> Result<StartingPoint> {
        let entries = self.entries.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        entries
            .iter()
            .find(|sp| sp.id == *id)
            .cloned()
            .context(format!("starting point not found: {id}"))
    }

    async fn storage_stats(&self) -> Result<StorageStats> {
        let entries = self.entries.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let total_size_bytes: u64 = entries.iter().map(|sp| sp.disk_usage_bytes).sum();
        let starting_point_count = entries.len() as u64;

        // Oldest age: difference between now and the earliest created_at.
        let oldest_age = entries
            .iter()
            .map(|sp| sp.created_at)
            .min()
            .map(|oldest| chrono::Utc::now() - oldest);

        // Per-repo breakdown.
        let mut per_repo_map = std::collections::HashMap::<String, (u64, u64)>::new();
        for sp in entries.iter() {
            let entry = per_repo_map.entry(sp.repo_url.clone()).or_default();
            entry.0 += sp.disk_usage_bytes;
            entry.1 += 1;
        }

        let per_repo = per_repo_map
            .into_iter()
            .map(|(repo_url, (size_bytes, count))| {
                ah_domain_types::starting_point::RepoStorageStats {
                    repo_url,
                    size_bytes,
                    count,
                }
            })
            .collect();

        Ok(StorageStats {
            total_size_bytes,
            starting_point_count,
            oldest_age,
            per_repo,
        })
    }

    // -----------------------------------------------------------------
    // Mutating operations
    // -----------------------------------------------------------------

    async fn create_clean_clone(&self, repo_url: &str, commit: &str) -> Result<StartingPoint> {
        let sp = self.make_starting_point(StartingPointKind::CleanClone, repo_url, commit);
        self.insert(sp)
    }

    async fn create_clean_build(
        &self,
        repo_url: &str,
        commit: &str,
        _build_config: &BuildConfig,
    ) -> Result<StartingPoint> {
        let sp = self.make_starting_point(StartingPointKind::CleanBuild, repo_url, commit);
        self.insert(sp)
    }

    async fn capture_dirty(&self, workspace: &PreparedWorkspace) -> Result<StartingPoint> {
        // Derive repo_url from the workspace exec_path and use a placeholder commit.
        // In the in-memory provider we don't have real VCS, so we use the path as
        // a stand-in for repo_url and a synthetic commit hash.
        let repo_url = workspace.exec_path.display().to_string();
        let commit = "dirty-capture";
        let sp = self.make_starting_point(StartingPointKind::Dirty, &repo_url, commit);
        self.insert(sp)
    }

    async fn prepare_workspace(
        &self,
        starting_point: &StartingPoint,
        working_copy_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        // Verify the starting point exists in our store.
        let _sp = self.get(&starting_point.id).await?;

        // Return a plausible PreparedWorkspace. The in-memory provider does
        // not create actual directories — this is purely for trait contract
        // verification.
        let exec_path =
            std::env::temp_dir().join(format!("ah-inmem-workspace-{}", starting_point.id.as_str()));

        Ok(PreparedWorkspace {
            exec_path,
            working_copy: working_copy_mode,
            provider: SnapshotProviderKind::Git,
            cleanup_token: format!("cleanup-{}", starting_point.id),
        })
    }

    async fn delete(&self, id: &StartingPointId) -> Result<()> {
        let mut entries = self.entries.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let original_len = entries.len();
        entries.retain(|sp| sp.id != *id);

        if entries.len() == original_len {
            anyhow::bail!("starting point not found: {id}");
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// StubFsSnapshotProvider — Layer 1 stub for testing Layer 2
// ---------------------------------------------------------------------------

/// A minimal [`FsSnapshotProvider`] stub for testing [`HostFsStartingPointProvider`].
///
/// This stub implements the Layer 1 trait with deterministic, in-memory
/// behaviour. It does not interact with any real filesystem — all paths
/// and IDs are synthetic.
///
/// Features:
/// - `kind()` returns [`SnapshotProviderKind::Git`] by default.
/// - `snapshot_now()` returns a [`SnapshotRef`] with a monotonically
///   increasing ID (`stub-snap-1`, `stub-snap-2`, ...).
/// - `branch_from_snapshot()` returns a [`PreparedWorkspace`] with a
///   synthetic temp path.
/// - `list_snapshots()` returns an empty vec.
/// - `mount_readonly()` returns an error (not needed for Layer 2 tests).
/// - `cleanup()` succeeds silently.
pub struct StubFsSnapshotProvider {
    /// Monotonic counter for generating deterministic snapshot IDs.
    next_snap_id: AtomicU64,
    /// The provider kind to report. Defaults to `Git`.
    provider_kind: SnapshotProviderKind,
}

impl StubFsSnapshotProvider {
    /// Create a new stub provider that reports as [`SnapshotProviderKind::Git`].
    pub fn new() -> Self {
        Self {
            next_snap_id: AtomicU64::new(1),
            provider_kind: SnapshotProviderKind::Git,
        }
    }

    /// Create a new stub provider that reports as the given provider kind.
    pub fn with_kind(kind: SnapshotProviderKind) -> Self {
        Self {
            next_snap_id: AtomicU64::new(1),
            provider_kind: kind,
        }
    }
}

impl Default for StubFsSnapshotProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FsSnapshotProvider for StubFsSnapshotProvider {
    fn kind(&self) -> SnapshotProviderKind {
        self.provider_kind.clone()
    }

    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: self.provider_kind.clone(),
            score: 50,
            supports_cow_overlay: false,
            notes: vec!["Stub provider for testing".to_string()],
            metadata: HashMap::new(),
        }
    }

    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        let id = self.next_snap_id.fetch_add(1, Ordering::Relaxed);
        Ok(PreparedWorkspace {
            exec_path: std::env::temp_dir().join(format!("ah-stub-workspace-{id}")),
            working_copy: mode,
            provider: self.provider_kind.clone(),
            cleanup_token: format!("stub-cleanup-{id}"),
        })
    }

    fn snapshot_now(
        &self,
        _ws: &PreparedWorkspace,
        label: Option<&str>,
    ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
        let id = self.next_snap_id.fetch_add(1, Ordering::Relaxed);
        Ok(SnapshotRef {
            id: format!("stub-snap-{id}"),
            label: label.map(String::from),
            provider: self.provider_kind.clone(),
            meta: HashMap::new(),
        })
    }

    fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
        // Read-only mounts are not needed for Layer 2 tests.
        Err(ah_fs_snapshots_traits::Error::provider(
            "StubFsSnapshotProvider does not support mount_readonly",
        ))
    }

    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        // Return a synthetic workspace derived from the snapshot ID.
        Ok(PreparedWorkspace {
            exec_path: std::env::temp_dir().join(format!("ah-stub-branch-{}", snap.id)),
            working_copy: mode,
            provider: self.provider_kind.clone(),
            cleanup_token: format!("stub-branch-cleanup-{}", snap.id),
        })
    }

    fn list_snapshots(
        &self,
        _directory: &Path,
    ) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
        Ok(Vec::new())
    }

    fn cleanup(&self, _token: &str) -> ah_fs_snapshots_traits::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// InMemoryAgentFsProvider — real FsCore in InMemory mode (M2)
// ---------------------------------------------------------------------------

/// A [`FsSnapshotProvider`] backed by a real `agentfs_core::FsCore` configured
/// with [`BackstoreMode::InMemory`].
///
/// This provider gives real CoW snapshot and branch semantics without touching
/// disk. It is intended for integration tests that need to exercise the full
/// Layer 2 -> Layer 1 path (via [`HostFsStartingPointProvider`]) with real
/// snapshot/branch lifecycle, as opposed to the [`StubFsSnapshotProvider`]
/// which uses purely synthetic IDs and paths.
///
/// # Design
///
/// - Wraps `Arc<agentfs_core::FsCore>` so the provider is `Send + Sync`.
/// - Maintains a "default" PID used for snapshot operations (registered as
///   pid=1, parent=1, uid=0, gid=0).
/// - Generates unique synthetic PIDs for each branch workspace via an
///   `AtomicU32` counter, starting at 1000 to avoid collisions with the
///   default PID.
///
/// # Mapping to `FsSnapshotProvider`
///
/// | Trait method                | FsCore method                          |
/// |-----------------------------|----------------------------------------|
/// | `snapshot_now()`            | `snapshot_create_for_pid()`            |
/// | `branch_from_snapshot()`    | `branch_create_from_snapshot()`        |
/// | `prepare_writable_workspace()` | creates branch from default, binds PID |
/// | `mount_readonly()`          | `export_snapshot()` to temp dir        |
/// | `list_snapshots()`          | `snapshot_list()`                      |
/// | `cleanup()`                 | `branch_delete()`                      |
#[cfg(feature = "test-support")]
pub struct InMemoryAgentFsProvider {
    /// The in-memory FsCore instance providing real CoW snapshot semantics.
    core: Arc<agentfs_core::FsCore>,
    /// Default PID used for snapshot/branch operations on the "main" branch.
    default_pid: agentfs_core::PID,
    /// Counter for generating unique synthetic process IDs for branch workspaces.
    /// Starts at 1000 to avoid collisions with the default PID (1).
    next_pid: std::sync::atomic::AtomicU32,
}

#[cfg(feature = "test-support")]
impl InMemoryAgentFsProvider {
    /// Create a new in-memory AgentFS provider.
    ///
    /// Initialises a `FsCore` with `BackstoreMode::InMemory` and registers
    /// a default process (pid=1) for snapshot operations.
    pub fn new() -> Self {
        let config = agentfs_core::FsConfig {
            backstore: agentfs_core::config::BackstoreMode::InMemory,
            ..Default::default()
        };
        let core =
            agentfs_core::FsCore::new(config).expect("in-memory FsCore creation should not fail");
        // Register a default process used for snapshot operations on the main branch.
        let default_pid = core.register_process(1, 1, 0, 0);
        Self {
            core: Arc::new(core),
            default_pid,
            next_pid: std::sync::atomic::AtomicU32::new(1000),
        }
    }

    /// Allocate the next unique synthetic PID and register it with FsCore.
    ///
    /// Each branch workspace gets its own PID so that FsCore can track
    /// per-process branch bindings independently.
    fn allocate_pid(&self) -> agentfs_core::PID {
        let pid_val = self.next_pid.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.core.register_process(pid_val, 1, 0, 0)
    }

    /// Access the underlying `FsCore` for advanced test scenarios
    /// (e.g. writing files into the VFS before snapshotting).
    pub fn core(&self) -> &agentfs_core::FsCore {
        &self.core
    }

    /// Access the default PID for direct FsCore operations in tests.
    pub fn default_pid(&self) -> &agentfs_core::PID {
        &self.default_pid
    }
}

#[cfg(feature = "test-support")]
impl Default for InMemoryAgentFsProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "test-support")]
impl FsSnapshotProvider for InMemoryAgentFsProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentFs
    }

    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentFs,
            score: 100,
            supports_cow_overlay: true,
            notes: vec!["In-memory AgentFS FsCore for testing".to_string()],
            metadata: HashMap::new(),
        }
    }

    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        // Take a snapshot of the current default branch state, then create
        // a new branch from it and bind a synthetic PID to the branch.
        let snapshot_id =
            self.core.snapshot_create_for_pid(&self.default_pid, None).map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "failed to create snapshot for workspace: {e}"
                ))
            })?;

        let branch_id = self.core.branch_create_from_snapshot(snapshot_id, None).map_err(|e| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "failed to create branch for workspace: {e}"
            ))
        })?;

        let pid = self.allocate_pid();
        self.core
            .bind_process_to_branch_for_interpose_with_pid(branch_id, pid.as_u32())
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "failed to bind PID to branch: {e}"
                ))
            })?;

        // The exec_path is synthetic — files live in FsCore's in-memory VFS.
        // Tests that need to verify file content should use FsCore API or export_snapshot.
        let exec_path = std::env::temp_dir().join(format!("ah-agentfs-inmem-{branch_id}"));

        Ok(PreparedWorkspace {
            exec_path,
            working_copy: mode,
            provider: SnapshotProviderKind::AgentFs,
            cleanup_token: branch_id.to_string(),
        })
    }

    fn snapshot_now(
        &self,
        ws: &PreparedWorkspace,
        label: Option<&str>,
    ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
        // Determine which PID to use for the snapshot. If the workspace has
        // a cleanup_token that looks like a branch ID (16 hex chars), we need
        // to find a PID bound to that branch. For simplicity in the in-memory
        // provider we use the default PID (which is on the default branch)
        // or, if a branch token is present, create a snapshot from the branch
        // by parsing the token.
        //
        // The HostFsStartingPointProvider calls snapshot_now on the workspace
        // that was prepared by prepare_writable_workspace or branch_from_snapshot,
        // both of which bind a synthetic PID. However, we don't track those PIDs
        // externally. Instead, we snapshot from the default PID which is always
        // on the default (main) branch. This is acceptable for M4 metadata-level
        // testing because the HostFsStartingPointProvider's create_clean_clone
        // does NOT actually call snapshot_now — it creates a synthetic snapshot ID.
        // The capture_dirty path DOES call snapshot_now, and we want it to work.
        let _ = ws; // The workspace is not used directly; we snapshot the default branch.
        let snapshot_id =
            self.core.snapshot_create_for_pid(&self.default_pid, label).map_err(|e| {
                ah_fs_snapshots_traits::Error::snapshot_creation(format!(
                    "failed to create snapshot: {e}"
                ))
            })?;

        Ok(SnapshotRef {
            id: snapshot_id.to_string(),
            label: label.map(String::from),
            provider: SnapshotProviderKind::AgentFs,
            meta: HashMap::new(),
        })
    }

    fn mount_readonly(&self, snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
        // Parse the snapshot ID from its hex string representation.
        let snapshot_id: agentfs_core::SnapshotId = snap.id.parse().map_err(|e: String| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "invalid snapshot ID '{}': {e}",
                snap.id
            ))
        })?;

        // Export to a temporary directory. The tempfile crate's TempDir would
        // normally be dropped, so we use tempfile::Builder to create a named
        // temp dir that persists (the caller is responsible for cleanup).
        let export_dir =
            tempfile::Builder::new().prefix("ah-agentfs-readonly-").tempdir().map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "failed to create temp dir for readonly mount: {e}"
                ))
            })?;

        // Persist the directory so it outlives this call. `keep()` consumes
        // the TempDir and returns its path without deleting the directory.
        // The caller is responsible for cleaning up the exported path.
        let export_path = export_dir.keep();

        self.core.export_snapshot(snapshot_id, &export_path, None).map_err(|e| {
            ah_fs_snapshots_traits::Error::provider(format!("failed to export snapshot: {e}"))
        })?;

        Ok(export_path)
    }

    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        // Parse the snapshot ID from its hex string representation.
        let snapshot_id: agentfs_core::SnapshotId = snap.id.parse().map_err(|e: String| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "invalid snapshot ID '{}': {e}",
                snap.id
            ))
        })?;

        let branch_id = self.core.branch_create_from_snapshot(snapshot_id, None).map_err(|e| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "failed to create branch from snapshot: {e}"
            ))
        })?;

        // Bind a synthetic PID to the new branch.
        let pid = self.allocate_pid();
        self.core
            .bind_process_to_branch_for_interpose_with_pid(branch_id, pid.as_u32())
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "failed to bind PID to branch: {e}"
                ))
            })?;

        // Synthetic exec_path — the files live in FsCore's in-memory VFS.
        let exec_path = std::env::temp_dir().join(format!("ah-agentfs-inmem-{branch_id}"));

        Ok(PreparedWorkspace {
            exec_path,
            working_copy: mode,
            provider: SnapshotProviderKind::AgentFs,
            cleanup_token: branch_id.to_string(),
        })
    }

    fn list_snapshots(
        &self,
        _directory: &Path,
    ) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
        let raw = self.core.snapshot_list();
        let snapshots = raw
            .into_iter()
            .map(|(snap_id, name)| SnapshotInfo {
                snapshot: SnapshotRef {
                    id: snap_id.to_string(),
                    label: name,
                    provider: SnapshotProviderKind::AgentFs,
                    meta: HashMap::new(),
                },
                // In-memory FsCore does not track creation timestamps.
                created_at: 0,
                session_id: None,
            })
            .collect();
        Ok(snapshots)
    }

    fn cleanup(&self, token: &str) -> ah_fs_snapshots_traits::Result<()> {
        // The cleanup token is a branch ID in 16-char hex format.
        let branch_id: agentfs_core::BranchId = token.parse().map_err(|e: String| {
            ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                "invalid branch ID in cleanup token '{}': {e}",
                token
            ))
        })?;

        self.core.branch_delete(branch_id, true).map_err(|e| {
            ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                "failed to delete branch {branch_id}: {e}"
            ))
        })?;

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Convenience constructor for HostFsStartingPointProvider (test-support only)
// ---------------------------------------------------------------------------

#[cfg(feature = "test-support")]
impl crate::HostFsStartingPointProvider {
    /// Create a `HostFsStartingPointProvider` backed by an in-memory AgentFS
    /// `FsCore`.
    ///
    /// This provides real CoW snapshot semantics without touching disk, making
    /// it ideal for integration tests that need to exercise the full Layer 2 ->
    /// Layer 1 path with realistic snapshot/branch lifecycle.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use ah_starting_point::HostFsStartingPointProvider;
    ///
    /// let provider = HostFsStartingPointProvider::in_memory();
    /// ```
    pub fn in_memory() -> Self {
        Self::new(Box::new(InMemoryAgentFsProvider::new()))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Smoke test: the in-memory provider can be created and used through
    /// the trait interface.
    #[tokio::test]
    async fn test_inmemory_provider_is_send_sync() {
        let provider: Box<dyn StartingPointProvider> =
            Box::new(InMemoryStartingPointProvider::new());

        // Verify it compiles as a trait object and is usable.
        let list = provider.list("https://example.com/repo").await.expect("list should succeed");
        assert!(list.is_empty());
    }

    /// Smoke test: the stub FsSnapshotProvider can be constructed and
    /// used through the trait interface.
    #[test]
    fn test_stub_fs_snapshot_provider_basics() {
        let stub = StubFsSnapshotProvider::new();

        // Kind should default to Git.
        assert_eq!(stub.kind(), SnapshotProviderKind::Git);

        // Capabilities should be detectable.
        let caps = stub.detect_capabilities(Path::new("/tmp/test"));
        assert_eq!(caps.kind, SnapshotProviderKind::Git);
        assert_eq!(caps.score, 50);

        // snapshot_now should return unique IDs.
        let ws = PreparedWorkspace {
            exec_path: PathBuf::from("/tmp/test-ws"),
            working_copy: WorkingCopyMode::Worktree,
            provider: SnapshotProviderKind::Git,
            cleanup_token: "test-token".to_string(),
        };
        let snap1 = stub.snapshot_now(&ws, Some("label-1")).expect("snapshot_now should succeed");
        let snap2 = stub.snapshot_now(&ws, None).expect("snapshot_now should succeed");
        assert_ne!(snap1.id, snap2.id, "snapshot IDs should be unique");

        // branch_from_snapshot should succeed.
        let branched = stub
            .branch_from_snapshot(&snap1, WorkingCopyMode::Worktree)
            .expect("branch_from_snapshot should succeed");
        assert!(
            branched.exec_path.display().to_string().contains(&snap1.id),
            "branched workspace path should reference the snapshot ID"
        );

        // list_snapshots should return empty.
        let snapshots =
            stub.list_snapshots(Path::new("/tmp")).expect("list_snapshots should succeed");
        assert!(snapshots.is_empty());

        // cleanup should succeed silently.
        stub.cleanup("any-token").expect("cleanup should succeed");

        // mount_readonly should error.
        assert!(stub.mount_readonly(&snap1).is_err());
    }
}
