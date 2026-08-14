// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A minimal [`FsSnapshotProvider`] stub for use as a default Layer 1 backend.
//!
//! [`StubFsSnapshotProvider`] implements the Layer 1 trait with deterministic,
//! in-memory behaviour. It does not interact with any real filesystem — all
//! paths and IDs are synthetic. This is useful both for testing and as a
//! default "no-op" backend when a real snapshot provider is not yet configured.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo, SnapshotRef,
};

/// A minimal [`FsSnapshotProvider`] stub that uses synthetic, in-memory state.
///
/// This stub does not interact with any real filesystem — all paths and IDs
/// are synthetic. It is suitable as a default Layer 1 backend when no real
/// snapshot provider is configured, and for testing [`HostFsStartingPointProvider`]
/// without requiring a real filesystem.
///
/// Features:
/// - `kind()` returns [`SnapshotProviderKind::Git`] by default.
/// - `snapshot_now()` returns a [`SnapshotRef`] with a monotonically
///   increasing ID (`stub-snap-1`, `stub-snap-2`, ...).
/// - `branch_from_snapshot()` returns a [`PreparedWorkspace`] with a
///   synthetic temp path.
/// - `list_snapshots()` returns an empty vec.
/// - `mount_readonly()` returns an error (not supported).
/// - `cleanup()` succeeds silently.
pub struct StubFsSnapshotProvider {
    /// Monotonic counter for generating deterministic snapshot IDs.
    next_snap_id: AtomicU64,
    /// The provider kind to report. Defaults to `Git`.
    provider_kind: SnapshotProviderKind,
    cleanup_error: Option<String>,
}

impl StubFsSnapshotProvider {
    /// Create a new stub provider that reports as [`SnapshotProviderKind::Git`].
    pub fn new() -> Self {
        Self {
            next_snap_id: AtomicU64::new(1),
            provider_kind: SnapshotProviderKind::Git,
            cleanup_error: None,
        }
    }

    /// Create a new stub provider that reports as the given provider kind.
    pub fn with_kind(kind: SnapshotProviderKind) -> Self {
        Self {
            next_snap_id: AtomicU64::new(1),
            provider_kind: kind,
            cleanup_error: None,
        }
    }

    /// Configure deterministic cleanup failure for lifecycle regression tests.
    pub fn with_cleanup_error(error: impl Into<String>) -> Self {
        Self {
            next_snap_id: AtomicU64::new(1),
            provider_kind: SnapshotProviderKind::Git,
            cleanup_error: Some(error.into()),
        }
    }

    fn cleanup_result(&self) -> ah_fs_snapshots_traits::Result<()> {
        match &self.cleanup_error {
            Some(error) => Err(ah_fs_snapshots_traits::Error::snapshot_cleanup(error)),
            None => Ok(()),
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

    fn delete_snapshot(&self, _snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<()> {
        self.cleanup_result()
    }

    fn cleanup(&self, _token: &str) -> ah_fs_snapshots_traits::Result<()> {
        self.cleanup_result()
    }
}
