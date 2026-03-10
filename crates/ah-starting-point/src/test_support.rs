// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-memory test double for `StartingPointProvider`.
//!
//! [`InMemoryStartingPointProvider`] stores starting points in a
//! `HashMap` in memory. It does NOT exercise real VCS or filesystem
//! operations — it is purely for verifying CRUD semantics of the
//! trait contract in unit and integration tests.
//!
//! For real integration testing with AgentFS `FsCore`, see the M2
//! test infrastructure.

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
}
