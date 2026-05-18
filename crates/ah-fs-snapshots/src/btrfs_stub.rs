// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stub implementation for Btrfs provider on non-unix platforms.
//!
//! Btrfs is a Linux filesystem and the snapshot provider delegates privileged
//! operations to `ah-fs-snapshots-daemon`, which is only built on unix. On
//! Windows we still need a type named `BtrfsProvider` so the `btrfs` feature
//! can be enabled workspace-wide without breaking the build; calls report a
//! zero-capability detection and return a clear error.

use crate::*;
use std::path::PathBuf;

pub struct BtrfsProvider;

impl BtrfsProvider {
    pub fn new() -> Self {
        Self
    }
}

impl Default for BtrfsProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FsSnapshotProvider for BtrfsProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::Btrfs
    }

    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: self.kind(),
            score: 0,
            supports_cow_overlay: false,
            notes: vec!["Btrfs is not supported on this platform".to_string()],
            metadata: std::collections::HashMap::new(),
        }
    }

    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        _mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        Err(Error::provider(
            "Btrfs is not supported on this platform",
        ))
    }

    fn snapshot_now(&self, _ws: &PreparedWorkspace, _label: Option<&str>) -> Result<SnapshotRef> {
        Err(Error::provider(
            "Btrfs is not supported on this platform",
        ))
    }

    fn mount_readonly(&self, _snap: &SnapshotRef) -> Result<PathBuf> {
        Err(Error::provider(
            "Btrfs is not supported on this platform",
        ))
    }

    fn branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        _mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        Err(Error::provider(
            "Btrfs is not supported on this platform",
        ))
    }

    fn list_snapshots(&self, _directory: &Path) -> Result<Vec<SnapshotInfo>> {
        Err(Error::provider(
            "Btrfs is not supported on this platform",
        ))
    }

    fn cleanup(&self, _token: &str) -> Result<()> {
        Err(Error::provider(
            "Btrfs is not supported on this platform",
        ))
    }
}
