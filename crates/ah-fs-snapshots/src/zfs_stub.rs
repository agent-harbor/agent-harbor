// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stub implementation for ZFS provider when the zfs feature is not enabled,
//! or when the host is not POSIX.
//!
//! ZFS allocation and teardown go through `ah-fs-snapshots-daemon`'s privileged
//! client, which only compiles on unix, so the real [`crate::zfs`] provider is
//! `#[cfg(all(feature = "zfs", unix))]`. The `ah-cli` call sites are NOT
//! cfg-gated — a `zfs:` cleanup token or a `--fs-snapshots=zfs` request is a
//! runtime input on every platform — so this stub must expose the same surface
//! and fail closed at runtime instead of failing to build.

use crate::*;
use ah_local_db::{ResourceIntent, ResourceIntentStore};
use std::path::PathBuf;

/// Stub ZFS provider that returns an error when used without the zfs feature.
#[derive(Clone, Default)]
pub struct ZfsProvider;

/// Stub allocation plan.
///
/// Uninhabited on purpose: the only constructors are
/// [`ZfsProvider::plan_writable_workspace`] and
/// [`ZfsProvider::plan_branch_from_snapshot`], which always fail here, so no
/// value of this type can exist and every method on it is statically
/// unreachable.
pub enum ZfsWorkspaceAllocationPlan {}

impl ZfsWorkspaceAllocationPlan {
    /// The durable resource kind this plan would allocate.
    pub fn resource_kind(&self) -> &'static str {
        match *self {}
    }

    /// Exact child-before-parent resource list used for renewal/confirmation.
    pub fn targets(&self) -> Vec<String> {
        match *self {}
    }
}

fn unavailable() -> Error {
    Error::provider(
        "ZFS support is not available on this platform - the privileged snapshot daemon is POSIX-only",
    )
}

impl ZfsProvider {
    /// Create a new ZFS provider stub.
    pub fn new() -> Self {
        Self
    }

    /// Plan an ordinary private snapshot/clone workspace without allocating it.
    pub fn plan_writable_workspace(
        &self,
        _repo: &Path,
        _branch_id: &str,
        _token: &str,
        _owner: &str,
    ) -> Result<ZfsWorkspaceAllocationPlan> {
        Err(unavailable())
    }

    /// Plan a writable clone of a retained starting-point snapshot.
    pub fn plan_branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        _branch_id: &str,
        _token: &str,
        _owner: &str,
    ) -> Result<ZfsWorkspaceAllocationPlan> {
        Err(unavailable())
    }

    /// Commit the durable intent and execute a previously planned allocation.
    pub async fn allocate_plan_after_intent_with_kind(
        &self,
        _store: &ResourceIntentStore,
        _plan: &ZfsWorkspaceAllocationPlan,
        _mode: WorkingCopyMode,
        _resource_kind: &str,
    ) -> anyhow::Result<(PreparedWorkspace, ResourceIntent)> {
        Err(unavailable().into())
    }

    /// Destroy the exact closure a durable intent authorizes.
    pub async fn cleanup_workspace_after_intent(
        &self,
        _store: &ResourceIntentStore,
        _cleanup_token: &str,
    ) -> anyhow::Result<ResourceIntent> {
        Err(unavailable().into())
    }

    /// Destroy an exact ephemeral workspace closure under stable identity.
    pub fn cleanup_workspace_exact(
        &self,
        _token: &str,
        _branch_id: &str,
        _lease_id: &str,
    ) -> Result<()> {
        Err(unavailable())
    }

    /// Authoritatively confirm an exact workspace closure is absent.
    pub fn confirm_workspace_absent_exact(
        &self,
        _token: &str,
        _branch_id: &str,
        _lease_id: &str,
    ) -> Result<bool> {
        Err(unavailable())
    }
}

impl FsSnapshotProvider for ZfsProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::Zfs
    }

    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: self.kind(),
            score: 0,
            supports_cow_overlay: false,
            notes: vec!["ZFS support not compiled in".to_string()],
            metadata: std::collections::HashMap::new(),
        }
    }

    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        _mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        Err(Error::provider(
            "ZFS support not compiled in - enable the 'zfs' feature",
        ))
    }

    fn snapshot_now(&self, _ws: &PreparedWorkspace, _label: Option<&str>) -> Result<SnapshotRef> {
        Err(Error::provider(
            "ZFS support not compiled in - enable the 'zfs' feature",
        ))
    }

    fn mount_readonly(&self, _snap: &SnapshotRef) -> Result<PathBuf> {
        Err(Error::provider(
            "ZFS support not compiled in - enable the 'zfs' feature",
        ))
    }

    fn branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        _mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        Err(Error::provider(
            "ZFS support not compiled in - enable the 'zfs' feature",
        ))
    }

    fn list_snapshots(&self, _directory: &Path) -> Result<Vec<SnapshotInfo>> {
        Err(Error::provider(
            "ZFS snapshots are not available on this platform",
        ))
    }

    fn cleanup(&self, _token: &str) -> Result<()> {
        Err(Error::provider(
            "ZFS support not compiled in - enable the 'zfs' feature",
        ))
    }
}

/// Non-POSIX counterpart of [`crate::zfs::allocate_zfs_after_intent`].
///
/// The real implementation drives `ah-fs-snapshots-daemon`'s privileged client,
/// which only compiles on unix, so there is nothing to allocate against here.
/// Fail rather than silently succeed: a caller that reaches this has asked for a
/// production ZFS workspace on a host with no ZFS, and returning `Ok` would hand
/// it a workspace that does not exist.
///
/// This symbol exists because `ah-cli`'s `agent::workspace` calls it whenever the
/// `zfs` FEATURE is on, without also gating on `unix` — so omitting it made
/// `cargo test -p ah-cli` fail to compile on Windows with E0425 (the parent
/// module exports it only under `all(feature = "zfs", unix)`).
pub async fn allocate_zfs_after_intent<T, F, Fut>(
    _store: &ah_local_db::ResourceIntentStore,
    _plan: &ah_local_db::ResourceIntentPlan,
    _allocate: F,
) -> anyhow::Result<(T, ah_local_db::ResourceIntent)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<(T, String)>>,
{
    anyhow::bail!("ZFS workspace allocation is not available on this platform")
}
