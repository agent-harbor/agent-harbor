// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-filesystem-backed `StartingPointProvider` implementation.
//!
//! [`HostFsStartingPointProvider`] is the primary production implementation
//! of the [`StartingPointProvider`] trait. It wraps a Layer 1
//! [`FsSnapshotProvider`] (ZFS, Btrfs, AgentFS, or Git) and adds
//! repository + commit + build lifecycle semantics on top.
//!
//! # Milestone scope
//!
//! - **M4**: Struct definition, in-memory metadata store, type mapping
//!   functions, and partial trait implementation (metadata-level CRUD
//!   without real VCS operations).
//! - **M5**: Full VCS cleanup for `create_clean_clone`, build execution
//!   for `create_clean_build`, and real snapshot integration.
//! - **M7**: Replace in-memory state with SQLite for cross-restart
//!   durability.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::fs_snapshots::WorkingCopyMode;
use ah_domain_types::starting_point::{
    BuildConfig, StartingPoint, StartingPointId, StartingPointKind, StorageBackend, StorageStats,
};
use ah_fs_snapshots_traits::{FsSnapshotProvider, PreparedWorkspace, SnapshotRef};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;

use crate::provider::StartingPointProvider;

// ---------------------------------------------------------------------------
// Internal state
// ---------------------------------------------------------------------------

/// In-memory metadata store for starting points.
///
/// Protected by `Arc<Mutex<...>>` to satisfy `Send + Sync` requirements.
/// Will be replaced by SQLite persistence in M7 for cross-restart durability.
struct HostFsState {
    /// All known starting points, ordered by insertion time.
    starting_points: Vec<StartingPoint>,
}

impl HostFsState {
    /// Create a new empty state.
    fn new() -> Self {
        Self {
            starting_points: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// HostFsStartingPointProvider
// ---------------------------------------------------------------------------

/// A [`StartingPointProvider`] backed by host filesystem snapshots.
///
/// This is the primary production implementation. It wraps a Layer 1
/// [`FsSnapshotProvider`] (ZFS, Btrfs, AgentFS, or Git) and adds
/// repository + commit + build lifecycle semantics.
///
/// For now (M4), metadata is stored in an in-memory map. M7 will
/// replace this with SQLite persistence for cross-restart durability.
pub struct HostFsStartingPointProvider {
    /// The Layer 1 filesystem snapshot provider.
    fs_provider: Box<dyn FsSnapshotProvider>,
    /// In-memory metadata store. Maps starting point IDs to their metadata.
    /// Will be replaced by SQLite in M7.
    state: Arc<Mutex<HostFsState>>,
    /// Monotonic counter for generating unique starting point IDs.
    /// Lives outside the Mutex to allow lock-free ID generation.
    next_id: AtomicU64,
}

impl HostFsStartingPointProvider {
    /// Create a new `HostFsStartingPointProvider` wrapping the given Layer 1 provider.
    ///
    /// The provider starts with an empty metadata store and an ID counter at 1.
    pub fn new(fs_provider: Box<dyn FsSnapshotProvider>) -> Self {
        Self {
            fs_provider,
            state: Arc::new(Mutex::new(HostFsState::new())),
            next_id: AtomicU64::new(1),
        }
    }

    /// Generate the next unique starting point ID (e.g. `sp-host-1`, `sp-host-2`).
    ///
    /// The `host` infix distinguishes IDs from the in-memory test provider's
    /// `sp-1`, `sp-2` pattern, making it easy to tell which provider created
    /// a given starting point during debugging.
    fn next_id(&self) -> StartingPointId {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        StartingPointId::new(format!("sp-host-{n}"))
    }

    /// Insert a starting point into the in-memory store and return a clone.
    fn insert(&self, sp: StartingPoint) -> Result<StartingPoint> {
        let mut state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;
        state.starting_points.push(sp.clone());
        Ok(sp)
    }
}

// ---------------------------------------------------------------------------
// Type mapping: Layer 1 (FsSnapshotProvider) <-> Layer 2 (StartingPointProvider)
// ---------------------------------------------------------------------------

/// Convert a Layer 1 [`SnapshotRef`] to a Layer 2 [`StartingPoint`].
///
/// Used when creating starting points from filesystem snapshots. The caller
/// must supply the repository URL, commit hash, and kind because these are
/// Layer 2 concepts that do not exist in the Layer 1 snapshot model.
///
/// The generated [`StartingPointId`] is derived from the snapshot's opaque
/// `id` field with a `sp-` prefix to make the provenance clear.
fn snapshot_ref_to_starting_point(
    id: StartingPointId,
    snap: &SnapshotRef,
    repo_url: &str,
    commit: &str,
    kind: StartingPointKind,
) -> StartingPoint {
    StartingPoint {
        id,
        kind,
        repo_url: repo_url.to_owned(),
        base_commit: commit.to_owned(),
        working_copy_patch: None,
        storage: StorageBackend::FsSnapshot {
            snapshot_id: snap.id.clone(),
            provider_kind: snap.provider.clone(),
        },
        created_at: chrono::Utc::now(),
        // Disk usage is not known at creation time in M4; will be populated
        // by Layer 1 queries in M5.
        disk_usage_bytes: 0,
        creation_duration: Duration::ZERO,
    }
}

/// Extract the Layer 1 snapshot ID from a Layer 2 [`StartingPoint`].
///
/// Returns the `snapshot_id` stored in the [`StorageBackend::FsSnapshot`]
/// variant. Panics if the storage backend is not `FsSnapshot` — this is an
/// internal invariant: `HostFsStartingPointProvider` only creates starting
/// points with `FsSnapshot` storage.
fn starting_point_snapshot_id(sp: &StartingPoint) -> &str {
    match &sp.storage {
        StorageBackend::FsSnapshot { snapshot_id, .. } => snapshot_id,
    }
}

// ---------------------------------------------------------------------------
// StartingPointProvider implementation (M4 partial scope)
// ---------------------------------------------------------------------------

#[async_trait]
impl StartingPointProvider for HostFsStartingPointProvider {
    // -----------------------------------------------------------------
    // Read-only operations
    // -----------------------------------------------------------------

    async fn list(&self, repo_url: &str) -> Result<Vec<StartingPoint>> {
        let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let mut matched: Vec<StartingPoint> = state
            .starting_points
            .iter()
            .filter(|sp| sp.repo_url == repo_url)
            .cloned()
            .collect();

        // Newest first, as specified by the trait contract.
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched)
    }

    async fn find(
        &self,
        repo_url: &str,
        commit: &str,
        kind: Option<StartingPointKind>,
    ) -> Result<Option<StartingPoint>> {
        let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let mut matched: Vec<&StartingPoint> = state
            .starting_points
            .iter()
            .filter(|sp| sp.repo_url == repo_url && sp.base_commit == commit)
            .filter(|sp| kind.is_none_or(|k| sp.kind == k))
            .collect();

        // Return the newest match.
        matched.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(matched.first().cloned().cloned())
    }

    async fn get(&self, id: &StartingPointId) -> Result<StartingPoint> {
        let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        state
            .starting_points
            .iter()
            .find(|sp| sp.id == *id)
            .cloned()
            .context(format!("starting point not found: {id}"))
    }

    async fn storage_stats(&self) -> Result<StorageStats> {
        let state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let total_size_bytes: u64 =
            state.starting_points.iter().map(|sp| sp.disk_usage_bytes).sum();
        let starting_point_count = state.starting_points.len() as u64;

        // Oldest age: difference between now and the earliest created_at.
        let oldest_age = state
            .starting_points
            .iter()
            .map(|sp| sp.created_at)
            .min()
            .map(|oldest| chrono::Utc::now() - oldest);

        // Per-repository breakdown.
        let mut per_repo_map = std::collections::HashMap::<String, (u64, u64)>::new();
        for sp in state.starting_points.iter() {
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
    // Mutating operations (M4 partial scope — metadata-level only)
    // -----------------------------------------------------------------

    /// Create a clean clone starting point (M4: metadata-level only).
    ///
    /// In M4, this creates a `StartingPoint` with `kind = CleanClone` and
    /// stores it in the in-memory metadata. It does NOT actually perform
    /// VCS cleanup (that is M5's responsibility). A synthetic snapshot
    /// reference is created using the Layer 1 provider's `snapshot_now()`
    /// against a temporary workspace, or — when that is not yet wired up —
    /// a placeholder snapshot ID is used.
    async fn create_clean_clone(&self, repo_url: &str, commit: &str) -> Result<StartingPoint> {
        let id = self.next_id();

        // M4: create a synthetic SnapshotRef since we don't have a real
        // workspace to snapshot yet. The snapshot_id is derived from the
        // starting point ID for traceability.
        let snapshot_id = format!("snap-{}", id.as_str());
        let provider_kind = self.fs_provider.kind();

        let sp = StartingPoint {
            id,
            kind: StartingPointKind::CleanClone,
            repo_url: repo_url.to_owned(),
            base_commit: commit.to_owned(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id,
                provider_kind,
            },
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 0,
            creation_duration: Duration::ZERO,
        };

        self.insert(sp)
    }

    /// Create a clean build starting point (M4: metadata-level only).
    ///
    /// In M4, this creates a `StartingPoint` with `kind = CleanBuild` and
    /// stores it. The actual build execution is M5's responsibility.
    async fn create_clean_build(
        &self,
        repo_url: &str,
        commit: &str,
        _build_config: &BuildConfig,
    ) -> Result<StartingPoint> {
        let id = self.next_id();
        let snapshot_id = format!("snap-{}", id.as_str());
        let provider_kind = self.fs_provider.kind();

        let sp = StartingPoint {
            id,
            kind: StartingPointKind::CleanBuild,
            repo_url: repo_url.to_owned(),
            base_commit: commit.to_owned(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id,
                provider_kind,
            },
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 0,
            creation_duration: Duration::ZERO,
        };

        self.insert(sp)
    }

    /// Capture a dirty starting point (M4: metadata-level only).
    ///
    /// In M4, this creates a `StartingPoint` with `kind = Dirty` by
    /// snapshotting the given workspace via the Layer 1 provider. This is
    /// the one mutating operation that CAN delegate to the real filesystem
    /// provider in M4, since it only needs `snapshot_now()`.
    async fn capture_dirty(&self, workspace: &PreparedWorkspace) -> Result<StartingPoint> {
        let id = self.next_id();

        // Delegate to Layer 1 to take a real snapshot of the workspace.
        let snap = self
            .fs_provider
            .snapshot_now(workspace, Some(&format!("dirty-{}", id.as_str())))
            .map_err(|e| anyhow::anyhow!("failed to snapshot workspace: {e}"))?;

        // Derive repo_url from the workspace path (best effort in M4).
        let repo_url = workspace.exec_path.display().to_string();
        let commit = "dirty-capture";

        let sp =
            snapshot_ref_to_starting_point(id, &snap, &repo_url, commit, StartingPointKind::Dirty);

        self.insert(sp)
    }

    /// Prepare a workspace from a starting point for agent execution.
    ///
    /// Delegates to the Layer 1 provider's `branch_from_snapshot()` to
    /// create a new writable branch from the starting point's backing
    /// snapshot. Returns an error if the starting point is not found or
    /// if the snapshot no longer exists.
    async fn prepare_workspace(
        &self,
        starting_point: &StartingPoint,
        working_copy_mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        // Verify the starting point exists in our metadata store.
        let _sp = self.get(&starting_point.id).await?;

        // Extract the Layer 1 snapshot ID and reconstruct a SnapshotRef
        // for the Layer 1 provider.
        let snapshot_id = starting_point_snapshot_id(starting_point);
        let snap = SnapshotRef {
            id: snapshot_id.to_owned(),
            label: None,
            provider: self.fs_provider.kind(),
            meta: std::collections::HashMap::new(),
        };

        // Delegate to Layer 1.
        let workspace = self
            .fs_provider
            .branch_from_snapshot(&snap, working_copy_mode)
            .map_err(|e| anyhow::anyhow!("failed to branch from snapshot: {e}"))?;

        Ok(workspace)
    }

    /// Delete a starting point and reclaim storage (M4: metadata-level only).
    ///
    /// In M4, this removes the starting point from the in-memory metadata
    /// store. It does NOT clean up the backing Layer 1 snapshot (that is
    /// M5's responsibility).
    async fn delete(&self, id: &StartingPointId) -> Result<()> {
        let mut state = self.state.lock().map_err(|e| anyhow::anyhow!("lock poisoned: {e}"))?;

        let original_len = state.starting_points.len();
        state.starting_points.retain(|sp| sp.id != *id);

        if state.starting_points.len() == original_len {
            bail!("starting point not found: {id}");
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::fs_snapshots::SnapshotProviderKind;

    /// Verify that `starting_point_snapshot_id` correctly extracts the
    /// snapshot ID from a `StorageBackend::FsSnapshot` variant.
    #[test]
    fn test_starting_point_snapshot_id_extraction() {
        let sp = StartingPoint {
            id: StartingPointId::new("sp-test-1"),
            kind: StartingPointKind::CleanClone,
            repo_url: "https://github.com/example/repo".to_string(),
            base_commit: "abc123".to_string(),
            working_copy_patch: None,
            storage: StorageBackend::FsSnapshot {
                snapshot_id: "snap-42".to_string(),
                provider_kind: SnapshotProviderKind::Git,
            },
            created_at: chrono::Utc::now(),
            disk_usage_bytes: 0,
            creation_duration: Duration::ZERO,
        };

        assert_eq!(starting_point_snapshot_id(&sp), "snap-42");
    }

    /// Verify that `snapshot_ref_to_starting_point` maps all fields correctly.
    #[test]
    fn test_snapshot_ref_to_starting_point_mapping() {
        let snap = SnapshotRef {
            id: "snap-original-123".to_string(),
            label: Some("test label".to_string()),
            provider: SnapshotProviderKind::Btrfs,
            meta: std::collections::HashMap::new(),
        };

        let id = StartingPointId::new("sp-mapped-1");
        let sp = snapshot_ref_to_starting_point(
            id.clone(),
            &snap,
            "https://github.com/test/repo",
            "deadbeef",
            StartingPointKind::CleanBuild,
        );

        assert_eq!(sp.id, id);
        assert_eq!(sp.kind, StartingPointKind::CleanBuild);
        assert_eq!(sp.repo_url, "https://github.com/test/repo");
        assert_eq!(sp.base_commit, "deadbeef");
        assert!(sp.working_copy_patch.is_none());
        assert_eq!(sp.disk_usage_bytes, 0);
        assert_eq!(sp.creation_duration, Duration::ZERO);

        // Verify storage backend references the original snapshot.
        match &sp.storage {
            StorageBackend::FsSnapshot {
                snapshot_id,
                provider_kind,
            } => {
                assert_eq!(snapshot_id, "snap-original-123");
                assert_eq!(*provider_kind, SnapshotProviderKind::Btrfs);
            }
        }

        // Verify the round-trip: extracting the snapshot ID from the
        // created starting point yields the original snapshot's ID.
        assert_eq!(starting_point_snapshot_id(&sp), "snap-original-123");
    }
}
