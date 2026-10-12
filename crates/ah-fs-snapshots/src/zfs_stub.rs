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
//!
//! On unix this file is not compiled, so nothing there notices a new provider
//! function without a stub. `tests/zfs_stub_surface_parity.rs` reads both
//! sources and fails on every platform until the new function is stubbed here
//! or listed as unix-only.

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

    /// Promote a session-owned workspace intent to a persistent one.
    pub async fn promote_workspace_intent_to_persistent(
        &self,
        _store: &ResourceIntentStore,
        _cleanup_token: &str,
    ) -> anyhow::Result<ResourceIntent> {
        Err(unavailable().into())
    }

    /// Wait out a busy dataset in a post-session teardown (no-op here).
    pub fn waiting_out_busy_teardown(self) -> Self {
        self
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

    /// Whether an exact workspace closure is still present.
    pub fn workspace_present_exact(
        &self,
        _token: &str,
        _branch_id: &str,
        _lease_id: &str,
    ) -> Result<bool> {
        Err(unavailable())
    }

    /// Where a dataset is currently mounted.
    ///
    /// `ah branch exec` / `ah branch enter` call this to refuse a ZFS branch
    /// whose clone is not mounted. It fails rather than returning `Ok(None)`:
    /// no ZFS mount can be queried here, and an error names that cause, where
    /// `None` would claim to know the dataset is unmounted. Either way the
    /// caller refuses to launch, so the check stays fail-closed.
    pub fn mounted_dataset_mountpoint(_dataset: &str) -> Result<Option<PathBuf>> {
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

// `allocate_zfs_after_intent` deliberately has NO stub here. It is write-ahead
// ledger orchestration, not a substrate call — see `crate::zfs_write_ahead`.
// A stub that bailed before committing the intent would invert R1, which
// requires the durable row to exist *before* the create is issued. The
// substrate-specific work lives in the caller's `allocate` closure, which is
// free to fail on a host with no ZFS; that leaves a reconcilable `creating`
// row rather than no trace at all.

#[cfg(test)]
mod tests {
    use super::*;

    /// `ah branch exec`'s mount check must refuse, not pass, on a host with no
    /// ZFS. Also the compile-time regression for the stub missing this function
    /// (which broke the default `ah-cli` build on Windows).
    #[test]
    fn mounted_dataset_mountpoint_fails_closed() {
        let error = ZfsProvider::mounted_dataset_mountpoint("pool/ah/branch-clone")
            .expect_err("the stub must not report a mount state it cannot know");
        assert!(
            error.to_string().contains("ZFS support is not available on this platform"),
            "unexpected error: {error}"
        );
    }
}
