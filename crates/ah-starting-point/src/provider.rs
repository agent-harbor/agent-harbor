// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `StartingPointProvider` trait — read-only operations.
//!
//! This trait defines the interface for querying starting points within
//! a single execution environment. Each environment (host, container, VM)
//! runs its own instance behind a REST access point.
//!
//! **Layer 2 vs Layer 1**: This trait is repository- and build-aware.
//! It wraps a `FsSnapshotProvider` (Layer 1) and adds repo+commit+build
//! lifecycle semantics. It does NOT duplicate `FsSnapshotProvider`.

use ah_domain_types::starting_point::{
    StartingPoint, StartingPointId, StartingPointKind, StorageStats,
};
use anyhow::Result;
use async_trait::async_trait;

/// Trait for querying starting points within a single execution environment.
///
/// Each environment (host, long-lived container, long-lived VM) runs its
/// own instance of this trait behind a REST access point. The host interacts
/// with remote environments by calling their REST API — there is no
/// `RemoteStartingPointProvider`.
///
/// # Current scope (M1)
///
/// This version includes only read-only query operations. Mutating
/// operations (`create_clean_clone`, `create_clean_build`, `capture_dirty`,
/// `prepare_workspace`, `delete`) will be added in M3.
#[async_trait]
pub trait StartingPointProvider: Send + Sync {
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
}
