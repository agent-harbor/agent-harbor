// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test doubles for `StartingPointProvider` and `FsSnapshotProvider`.
//!
//! [`InMemoryStartingPointProvider`] stores starting points in a
//! `HashMap` in memory. It does NOT exercise real VCS or filesystem
//! operations — it is purely for verifying CRUD semantics of the
//! trait contract in unit and integration tests.
//!
//! [`StubFsSnapshotProvider`] is defined in the `stub_provider` module
//! (always available) and re-exported from the crate root. It is a
//! minimal Layer 1 stub that implements [`FsSnapshotProvider`] with
//! deterministic, in-memory behaviour.
//!
//! For real integration testing with AgentHarborFS `FsCore`, see the M2
//! test infrastructure.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{
    BuildConfig, StartingPoint, StartingPointId, StartingPointKind, StorageBackend, StorageStats,
};
use ah_fs_snapshots_traits::PreparedWorkspace;
use anyhow::{Context, Result};
use async_trait::async_trait;

use crate::provider::StartingPointProvider;

// These imports are used by InMemoryAgentHarborFsProvider (requires test-support feature)
// and by the unit test module. They are not needed by InMemoryStartingPointProvider
// alone, so we gate them to avoid unused-import warnings when compiling with
// cfg(test) but without the test-support feature.
#[cfg(feature = "test-support")]
use ah_fs_snapshots_traits::{FsSnapshotProvider, ProviderCapabilities, SnapshotInfo, SnapshotRef};
#[cfg(feature = "test-support")]
use std::path::{Path, PathBuf};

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
            artifact: None,
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 0,
            creation_duration: Duration::ZERO,
            last_used_at: None,
            use_count: 0,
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

    async fn cleanup_workspace(&self, _workspace: &PreparedWorkspace) -> Result<()> {
        Ok(())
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

// Re-export StubFsSnapshotProvider from the always-available stub_provider module
// for backward compatibility with code that imports it from test_support.
pub use crate::stub_provider::{StubFsSnapshotProvider, StubSnapshotPresence};

// ---------------------------------------------------------------------------
// InMemoryAgentHarborFsProvider — real FsCore in InMemory mode (M2)
// ---------------------------------------------------------------------------

/// A [`FsSnapshotProvider`] backed by a real `agentharborfs_core::FsCore` configured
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
/// - Wraps `Arc<agentharborfs_core::FsCore>` so the provider is `Send + Sync`.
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
pub struct InMemoryAgentHarborFsProvider {
    /// The in-memory FsCore instance providing real CoW snapshot semantics.
    core: Arc<agentharborfs_core::FsCore>,
    /// Default PID used for snapshot/branch operations on the "main" branch.
    default_pid: agentharborfs_core::PID,
    /// Counter for generating unique synthetic process IDs for branch workspaces.
    /// Starts at 1000 to avoid collisions with the default PID (1).
    next_pid: std::sync::atomic::AtomicU32,
}

#[cfg(feature = "test-support")]
impl InMemoryAgentHarborFsProvider {
    /// Create a new in-memory AgentHarborFS provider.
    ///
    /// Initialises a `FsCore` with `BackstoreMode::InMemory` and registers
    /// a default process (pid=1) for snapshot operations.
    pub fn new() -> Self {
        let config = agentharborfs_core::FsConfig {
            backstore: agentharborfs_core::config::BackstoreMode::InMemory,
            ..Default::default()
        };
        let core = agentharborfs_core::FsCore::new(config)
            .expect("in-memory FsCore creation should not fail");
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
    fn allocate_pid(&self) -> agentharborfs_core::PID {
        let pid_val = self.next_pid.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.core.register_process(pid_val, 1, 0, 0)
    }

    /// Access the underlying `FsCore` for advanced test scenarios
    /// (e.g. writing files into the VFS before snapshotting).
    pub fn core(&self) -> &agentharborfs_core::FsCore {
        &self.core
    }

    /// Access the default PID for direct FsCore operations in tests.
    pub fn default_pid(&self) -> &agentharborfs_core::PID {
        &self.default_pid
    }
}

#[cfg(feature = "test-support")]
impl Default for InMemoryAgentHarborFsProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "test-support")]
impl FsSnapshotProvider for InMemoryAgentHarborFsProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }

    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentHarborFs,
            score: 100,
            supports_cow_overlay: true,
            notes: vec!["In-memory AgentHarborFS FsCore for testing".to_string()],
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
        let exec_path = std::env::temp_dir().join(format!("ah-agentharborfs-inmem-{branch_id}"));

        Ok(PreparedWorkspace {
            exec_path,
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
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
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::new(),
        })
    }

    fn mount_readonly(&self, snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
        // Parse the snapshot ID from its hex string representation.
        let snapshot_id: agentharborfs_core::SnapshotId =
            snap.id.parse().map_err(|e: String| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "invalid snapshot ID '{}': {e}",
                    snap.id
                ))
            })?;

        // Export to a temporary directory. The tempfile crate's TempDir would
        // normally be dropped, so we use tempfile::Builder to create a named
        // temp dir that persists (the caller is responsible for cleanup).
        let export_dir = tempfile::Builder::new()
            .prefix("ah-agentharborfs-readonly-")
            .tempdir()
            .map_err(|e| {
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
        let snapshot_id: agentharborfs_core::SnapshotId =
            snap.id.parse().map_err(|e: String| {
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
        let exec_path = std::env::temp_dir().join(format!("ah-agentharborfs-inmem-{branch_id}"));

        Ok(PreparedWorkspace {
            exec_path,
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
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
                    provider: SnapshotProviderKind::AgentHarborFs,
                    meta: HashMap::new(),
                },
                // In-memory FsCore does not track creation timestamps.
                created_at: 0,
                session_id: None,
            })
            .collect();
        Ok(snapshots)
    }

    fn delete_snapshot(&self, snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<()> {
        if snap.provider != SnapshotProviderKind::AgentHarborFs {
            return Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                "snapshot provider {:?} does not match AgentHarborFS",
                snap.provider
            )));
        }
        let snapshot_id: agentharborfs_core::SnapshotId =
            snap.id.parse().map_err(|e: String| {
                ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                    "invalid snapshot ID for deletion '{}': {e}",
                    snap.id
                ))
            })?;

        self.core.snapshot_delete(snapshot_id).map_err(|e| {
            ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                "failed to delete snapshot {snapshot_id}: {e}"
            ))
        })
    }

    fn cleanup(&self, token: &str) -> ah_fs_snapshots_traits::Result<()> {
        // Workspace cleanup tokens are canonical BranchId encodings. Snapshot
        // IDs use the separate delete_snapshot path and are never accepted as
        // branch cleanup authority.
        let branch_id: agentharborfs_core::BranchId = token.parse().map_err(|e: String| {
            ah_fs_snapshots_traits::Error::snapshot_cleanup(format!(
                "invalid branch ID in cleanup token '{}': {e}",
                token
            ))
        })?;
        if branch_id == agentharborfs_core::BranchId::DEFAULT {
            return Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(
                "the default AgentHarborFS branch is not valid workspace cleanup authority",
            ));
        }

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
    /// Create a `HostFsStartingPointProvider` backed by an in-memory AgentHarborFS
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
        Self::new(Box::new(InMemoryAgentHarborFsProvider::new()))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_fs_snapshots_traits::FsSnapshotProvider;
    use std::path::{Path, PathBuf};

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
