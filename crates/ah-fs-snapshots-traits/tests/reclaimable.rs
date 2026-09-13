// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-provider snapshot reclaimable-bytes semantics (Session-Analytics M2).
//!
//! Real ZFS/btrfs pools are not available in this environment, so the
//! providers are modeled by test doubles whose `snapshot_usage()` returns
//! the exact shape each real backend produces:
//!
//! - ZFS (`zfs list -o used,referenced`) and btrfs (`qgroup show -e`)
//!   report both exclusive and referenced bytes, so their snapshots are
//!   `Reclaimable` with `reclaimable_bytes <= nominal_bytes` (CoW sharing).
//! - The git provider reports neither (its default `snapshot_usage`), so
//!   with a logical-size fallback it is `NominalOnly` and, without one,
//!   `NotReportable`.
//! - AgentHarborFS interpose snapshots do not capture content
//!   (`captures_content == false`), so they are always `NotReportable`.
//!
//! Validates specs/Public/Session-Analytics.md §"Snapshot Disk Accounting
//! & Reclamation".
//!
//! @tag agentharborfs
//! @tag analytics
//! @spec specs/Public/Session-Analytics.md

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_fs_snapshots_traits::{
    Error, FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, Result,
    SessionSnapshotFootprint, SnapshotInfo, SnapshotProviderKind, SnapshotRef,
    SnapshotReportability, SnapshotUsage, WorkingCopyMode,
};

/// A provider whose disk-usage answer is fully scripted, plus a record of
/// the snapshots it was asked to delete. Every other trait method is a
/// deliberate `unimplemented`-style error so the tests only exercise the
/// accounting surface under test.
struct FakeProvider {
    kind: SnapshotProviderKind,
    usage: SnapshotUsage,
    deleted: Arc<Mutex<Vec<String>>>,
    supports_delete: bool,
}

impl FakeProvider {
    fn new(kind: SnapshotProviderKind, usage: SnapshotUsage, supports_delete: bool) -> Self {
        Self {
            kind,
            usage,
            deleted: Arc::new(Mutex::new(Vec::new())),
            supports_delete,
        }
    }
}

impl FsSnapshotProvider for FakeProvider {
    fn kind(&self) -> SnapshotProviderKind {
        self.kind.clone()
    }

    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: self.kind(),
            score: 1,
            supports_cow_overlay: false,
            notes: Vec::new(),
            metadata: HashMap::new(),
        }
    }

    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        _mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        Err(Error::provider("not implemented for fake provider"))
    }

    fn snapshot_now(&self, _ws: &PreparedWorkspace, _label: Option<&str>) -> Result<SnapshotRef> {
        Err(Error::provider("not implemented for fake provider"))
    }

    fn mount_readonly(&self, _snap: &SnapshotRef) -> Result<PathBuf> {
        Err(Error::provider("not implemented for fake provider"))
    }

    fn branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        _mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        Err(Error::provider("not implemented for fake provider"))
    }

    fn list_snapshots(&self, _directory: &Path) -> Result<Vec<SnapshotInfo>> {
        Err(Error::provider("not implemented for fake provider"))
    }

    fn snapshot_usage(&self, _snap: &SnapshotRef) -> Result<SnapshotUsage> {
        Ok(self.usage.clone())
    }

    fn delete_snapshot(&self, snap: &SnapshotRef) -> Result<()> {
        if !self.supports_delete {
            // Mirror the trait default so git-style providers reject deletes.
            return Err(Error::provider(format!(
                "{:?} provider does not support individual snapshot deletion",
                self.kind()
            )));
        }
        self.deleted.lock().expect("deleted mutex poisoned").push(snap.id.clone());
        Ok(())
    }

    fn cleanup(&self, _token: &str) -> Result<()> {
        Ok(())
    }
}

fn snap(id: &str) -> SnapshotRef {
    SnapshotRef {
        id: id.to_string(),
        label: None,
        provider: SnapshotProviderKind::Auto,
        meta: HashMap::new(),
    }
}

#[test]
fn test_snapshot_reclaimable_bytes_per_provider() {
    // ZFS: exclusive < referenced because blocks are shared with the parent.
    let zfs = FakeProvider::new(
        SnapshotProviderKind::Zfs,
        SnapshotUsage {
            used_bytes: Some(4_096),
            referenced_bytes: Some(16_384),
            captures_content: true,
            notes: None,
        },
        true,
    );
    // Btrfs: qgroup exclusive/referenced, also CoW-shared.
    let btrfs = FakeProvider::new(
        SnapshotProviderKind::Btrfs,
        SnapshotUsage {
            used_bytes: Some(2_048),
            referenced_bytes: Some(10_240),
            captures_content: true,
            notes: None,
        },
        true,
    );
    // Git: default provider reports neither figure.
    let git = FakeProvider::new(
        SnapshotProviderKind::Git,
        SnapshotUsage {
            used_bytes: None,
            referenced_bytes: None,
            captures_content: true,
            notes: None,
        },
        false,
    );
    // AgentHarborFS interpose: metadata-only, captures no content.
    let interpose = FakeProvider::new(
        SnapshotProviderKind::AgentHarborFs,
        SnapshotUsage {
            used_bytes: None,
            referenced_bytes: None,
            captures_content: false,
            notes: Some("interpose metadata-only".to_string()),
        },
        true,
    );

    // ZFS / btrfs report reclaimable, and it is <= nominal.
    for provider in [&zfs, &btrfs] {
        let usage = provider.snapshot_usage(&snap("s1")).expect("usage");
        let report = usage.reportability(None);
        match report {
            SnapshotReportability::Reclaimable {
                reclaimable_bytes,
                nominal_bytes,
            } => {
                assert!(
                    reclaimable_bytes <= nominal_bytes,
                    "{:?}: reclaimable {reclaimable_bytes} must be <= nominal {nominal_bytes}",
                    provider.kind()
                );
                assert!(
                    reclaimable_bytes > 0 && reclaimable_bytes < nominal_bytes,
                    "{:?}: CoW sharing means exclusive is a strict fraction of nominal",
                    provider.kind()
                );
            }
            other => panic!("{:?} must be Reclaimable, got {other:?}", provider.kind()),
        }
    }

    // Git with a logical-size fallback is nominal-only (never reclaimable).
    let git_usage = git.snapshot_usage(&snap("s1")).expect("usage");
    assert_eq!(
        git_usage.reportability(Some(12_345)),
        SnapshotReportability::NominalOnly {
            nominal_bytes: 12_345
        },
        "git reports nominal only"
    );
    // Git without any size figure is not reportable at all.
    assert_eq!(
        git_usage.reportability(None),
        SnapshotReportability::NotReportable,
        "git with no logical size is not reportable"
    );

    // AgentHarborFS interpose is never reportable, even with a fallback size.
    let interpose_usage = interpose.snapshot_usage(&snap("s1")).expect("usage");
    assert_eq!(
        interpose_usage.reportability(Some(99_999)),
        SnapshotReportability::NotReportable,
        "interpose captures no content and must not report a byte count"
    );

    // Aggregate footprint: all-reclaimable set is trustworthy; mixing in a
    // nominal-only or not-reportable snapshot flips the reportable flag but
    // still sums nominal bytes.
    let zfs_report = zfs.snapshot_usage(&snap("s1")).unwrap().reportability(None);
    let btrfs_report = btrfs.snapshot_usage(&snap("s1")).unwrap().reportability(None);
    let all_reclaimable =
        SessionSnapshotFootprint::from_reportabilities([&zfs_report, &btrfs_report]);
    assert_eq!(all_reclaimable.snapshot_count, 2);
    assert_eq!(all_reclaimable.total_nominal_bytes, 16_384 + 10_240);
    assert_eq!(all_reclaimable.total_reclaimable_bytes, 4_096 + 2_048);
    assert!(all_reclaimable.reclaimable_reportable);

    let git_report = git_usage.reportability(Some(12_345));
    let mixed = SessionSnapshotFootprint::from_reportabilities([&zfs_report, &git_report]);
    assert_eq!(mixed.snapshot_count, 2);
    assert_eq!(mixed.total_nominal_bytes, 16_384 + 12_345);
    assert_eq!(
        mixed.total_reclaimable_bytes, 4_096,
        "only zfs contributes reclaimable"
    );
    assert!(
        !mixed.reclaimable_reportable,
        "a nominal-only snapshot makes the reclaimable aggregate a lower bound"
    );
}

#[test]
fn test_delete_verb_generalizes_and_git_rejects() {
    let zfs = FakeProvider::new(SnapshotProviderKind::Zfs, SnapshotUsage::default(), true);
    zfs.delete_snapshot(&snap("dataset@ah_snap_1"))
        .expect("zfs delete routes through provider");
    assert_eq!(
        zfs.deleted.lock().unwrap().as_slice(),
        ["dataset@ah_snap_1"],
        "the trait-level delete verb reaches the provider backend"
    );

    let git = FakeProvider::new(SnapshotProviderKind::Git, SnapshotUsage::default(), false);
    assert!(
        git.delete_snapshot(&snap("commit-abc")).is_err(),
        "git snapshots are commits; individual deletion is unsupported"
    );
}
